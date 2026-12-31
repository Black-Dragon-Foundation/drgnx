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
  `drop_order`, `hint`, `label`, `gap`, `focused`, `max_rows`, `group`, `pad`, `centre`, `cut`, `share`, `at_most`, `wrap`.
- Text in too little room: in a row, a `cut` text gives up width when the row does not hold its blocks. A text that is
  narrower than its words ends in an ellipsis. A `wrap` text breaks into lines at spaces and grows in height; the layout
  keeps the lines that it set, and the drawing draws these and never breaks the text itself. A block of a
  row with `share` has at most that part of the row while the row is too narrow, and one with `at_most` (`most` in Luau) is
  never wider than that: the tabs of a strip have both.
- `when`, `switch` and `each` have no box of their own: their blocks are blocks of the track that holds them, with its
  axis, gap, alignment and room. A `when` or an `each` with a width, height, gap, padding, surface, press, role or
  `drop_order` is a box. A box of blocks in a row (also a `show`) lays them along that row.
- `ui.state(name, init)` is a state found by its name and the instance's key path: a list item scrolled out and back,
  or a document closed and opened again, finds it.
- Structure: `when(cond, f)` builds F's blocks when COND becomes true and drops them, with their own slab of cells,
  when it becomes false. `switch(v, arms)` builds the arm for V's value. `each(l, f)` builds every item; `list(l, f)`
  builds the rows in view and one screen of overscan above and below (`Documents::set_window`, which the layout
  writes). Each item has its own slab, and its key path names the object, so an item keeps its blocks while its object
  stays in the rows.
- `room(widths, heights, f)` is a column that can hold other blocks in a narrow or a low place. F gets a state: how many
  of the widths and of the heights the column has reached. The layout writes it before the frame is drawn, as it writes a
  list's window. A field or a list outside the `when` that reads the state stays the same block at each size.
- `row(f).free_room()` is a row with a name, a part beside it and parts at its end (the title row). It keeps 60 px free in
  one piece, for the window to be moved by, and in too little room it gives way in this order
  (`crates/ui/mynd/src/layout/free_room.rs`): the parts with a `drop_order` go; then the name is cut, to 76. The first two
  blocks are the name and the part beside it.
- `view(v).line_numbers()` is the gutter of a file. `line_numbers_from(n)` is the gutter of a text that was taken out of
  a file: its first line has the number N, and its cursor shows only while the view has the focus.
- `item_row(says, f)` is for a list whose item has more than its row (a heading over the first of a group): the selection is
  drawn on this row and not on the whole item, a click on the heading selects nothing, and SAYS computes what an assistive
  technology calls the item. The row can have a `press` for a click; Tab stops at the list and not at the row.
- `.strong_selected()` on a text or an icon gives it the colour of the text while it is on a selection's surface.
- `why()` on a text in a `disabled` block keeps the text's colour, because it says why the block is off.
- `marks(&[(from, to)])` on a text of one line tints the parts that a search found. They are bytes of the text. With
  `marks_ink` their letters have the accent's colour, and there is no tint.
- `decorate(list, Deco::Match)` on a view tints what a search found, with a hairline in the accent round it. High contrast
  has a line under the letters in place of both, as it has for `marks`.
- `Documents::sync(e)` brings these structure blocks to their formulas, in document order; the frame runs it.

## The kit

`mynd::kit` has the parts that a view is made of, and one table of their sizes (`kit::size`: the spacing steps 4, 8, 12,
16, 24 and the named heights). A view puts parts together. It sets no row height, padding or indent of its own, and it
uses no blank characters for space. Each part is a method of `Ui`; Luau has `ui.list_row`, `ui.section`, `ui.notice`
and `ui.keycap`.

| Part | Size | What it is |
|---|---|---|
| `tree_row`, `tree_lead` | 26 high; 16 per level; chevron column 14 | A tree's row. `tree_lead` is the depth's room and the chevron column; a row with no chevron leaves it empty, so the icons of one depth are in one column |
| `list_row` | 30 | An icon, a name, what it is, a key at the end |
| `menu_row` | 32 | A row of a plain list of commands |
| `pane_head` | 34 | A pane's title and its buttons. The title is the first block, a text: in too little room it is cut before a chip or a button leaves the head |
| `section_title` | 24 | The title over a section, in the section role |
| `keycap` | 18 | A key hint: one line round the key's name, two px thick below |
| `chip` | 20 | A short word on a tint, with an optional icon. With `.cut()` a row that is too narrow may cut its word |
| `field_box` | 28 | A field inside a card (a filter, a query). It has the room at the sides, a plain field in it has none. While the field has the keys the box has the focus ring and a soft line of 2 px outside it (high contrast: the ring alone) |
| `notice` | as high as its text | What is so and why, in the colour of its tone (info, ok, warn, error); the text wraps |
| `notice_link` | as high as its text | A `notice` of one sentence that goes on in a link: on its line, or under it when there is no room |
| `empty_state` | as high as its blocks | An icon of 28, a title, a sentence and what to do, at the start edge. `empty_state_rich` takes a sentence of several looks (a path in the code font) |
| `note` | as high as its text | What is so with the thing that the pane shows, and buttons under the words. With no tone nothing is wrong: the box has no tint |
| `ask_box` | as high as its blocks | A question that waits for the user. Its ring is the focus ring while something in it has the keys (high contrast: 2 px wide then) |
| `key_words` | the cap 18 | A key and what it does, on a tint: both are muted, as the subtle colour is too weak there |
| `code_box` | 18 a line | What a program said, in small code |
| `code_reader` | 18 a line, at most the height that it is given | Code that is only read. When it is longer than its box, a line under it says how many lines follow, with a button that goes on. The layout counts them, so the number is right after a resize too |
| `dialog` | 400 wide, 96 under the top (108 over a list of two rows or more) | A question over a pane, in a `stack` with the pane's column. In a pane with less room it is as wide as the pane. Its buttons stand at the end edge |
| `menu`, `menu_item` | 220 to 320 wide; 26 | The one form of a menu, and its rows (`MenuRow`: the words, the key, a line over it, why it is off, a check, red) |
| `group_line` | 26 | The heading of a group of a list's rows: its words, and what a click does |
| `talk_list` | | A list that is only read and stands on its end while more comes, until the user scrolls it. It says how many rows are below its view. `newer_pill` over its foot goes back to the end; `pill_room` under the list, in one column with it, keeps the pill off the lines |
| `rich` | the line of its style | Static words of several looks (`Ink`: strong, italic, code, link, added, gone) as one text, with its lines broken at its width |
| `said_by_user` | at most 300 wide | What the user said, on a surface at the end edge |
| `step_line`, `parting_line` | 24 | A line of what was done; words between two hairlines |
| `.selectable(part)` on a `rich` | | The user selects its words with the pointer, on over the other texts of its list (`mynd/src/picked.rs`). A place in them is the key of the row, the number PART of the text in the row and a byte ([`Spot`]). The kit keeps the selection of a list by its group; its host says what is copied, as it knows the rows that are not in view |
| `composer` | 1 to 8 rows of 20 | The field of a talk: a view of words (`Documents::open_words`) with a hint, over a row of buttons. `queue_line` is what waits for its turn, over it |
| `goes_with` | 20 | Something that goes with the message, over its text in the `composer`: an icon, words, and a cross that takes it away |
| `result_line` | 32 | What the talk brought, over its field, with a button |
| `foot_buttons`, `foot_line` | the line 34 | Buttons at the foot of a pane, and a line there about another place |
| `dot` | 8 | The state of a thing: `Runs` (with a halo), `Done`, `NeedsYou`, `Waits`, `Failed`, `Off` (a ring). The words beside it say the same |
| `disc` | 16; 22 wide with two letters, and 6 more for each other one | The sign of an agent on a colour: a letter, and its number when it is not the first one |
| `big_disc` | 20; 28 wide with two letters, and 6 more for each other one | The `disc` in the head of a page |
| `progress` | 4 | How far something is, as a line |
| `centred_end` | as high as its place | A page with nothing more to do: an icon, a title, a sentence and a button in the middle |
| `.badge(words)` on an icon button | 14 | A small number on its upper corner; none for an empty one |
| `.danger()` on a button | | It ends or deletes something for good |
| `.lead(icon)` on a button | 14 | A picture before its words |
| `.gap(lp)` on a list | | The room after each row, the last one too |
| `.flow()`, `.flow_end()` on a row | | Blocks that do not fit go on in the next line, at the start or at the end edge |
| `.shrink()`, `.max_height(lp)`, `.reader()` on a list | | It is as high as its rows until its pane is full, or until LP; a reader has no selection, and the keys scroll it |
| `.thumb()` on a list | 4 wide | Where the part in view is, 2 px from the end edge, in the padding beside the list when there is one, so that it lies on no row; none while all rows are in view. It takes no click |
| `.large()` on a field | the text 15 px, the caret 2 by 18 | The field of the card. `.head()` alone keeps the size of the other fields |
| `command_button` | 26 | A button that runs a command and says its title; `.primary()` is the one action of its view. A main button that is off has no surface: a quiet ring and subtle words, which can still be read (high contrast: the weakest ring and the disabled words, because its subtle ones are near the full ones) |
| `.key_hint(key)` on a button | the cap 18 | The key that runs the button too, after its words; on a main button it is as strong as the words, on another one weaker. With `.cut()` the words end in an ellipsis and the key stays whole; a `.flat()` one has less room at its sides, and muted words until the pointer is on it |
| `choice` | 28; each part 24 | One of several is on (a filter, a scope): each part runs a command. `small_choice` is one for the head of a small card. The parts of a `wide_choice` share the whole width of its place |
| `drop_down` | 26; 200 wide | One of a longer set of values, each with its words. It is one stop of Tab; Enter, an arrow or a click opens the list, a first letter goes to the next value with it, Escape closes it. The list lies over the page and stays inside the window. The kit gives the chosen value to the host (`Documents::take_given`) |
| `number_field` | field 88 wide, then the unit | A number with bounds. It gives its number at Enter or when the keys leave it, never at each key. A text that is no number in the bounds is refused with the bounds in words and stays. Escape puts the old number back. A new value of the host replaces only a text that nobody edited; else a line says that the value changed in the file |
| `toggle` | 30 by 18 | A switch. The place of its knob says if it is on, not only its colour |
| `mark_box` | 14; a marked one 16 in the same place | The box of a row that can be marked: an empty ring, or the number of the mark on the accent. A click on it runs a command on the row |
| `check_box` | 14 | The box of a row that is chosen or not: an empty ring, or a check on the accent. `part_box` is the one of a heading whose rows are chosen in part: a bar on the accent |
| `initial` | 16 | The sign of one of several writers: the first letter of its name in a round spot of its colour |
| `strip` | 34, and a second row for its buttons | A line over a text: an icon, a sentence, one more, and buttons. In too little room the buttons go to a second row, then the second sentence goes, then the names are `cut` (`.share` says how much of the row a name may take). A sentence that must be read is a `wrap` text of its own between the words and the buttons: it stays after the words while both fit on one row, else it goes to a row under them, and never away. A button is never cut. A button with `.quiet()` has no surface (high contrast: a line round it), and the cap of a key in a button leaves the focus ring free |

Text roles (`stafr::settings::Role`, keys `font.<role>.*`): `label` (12.5 px), `label-strong` (12.5 px 600), `button`
(12.5 px 500), `button-small` (12 px 500), `small` (12 px), `section` (11.5 px 600), `group` (12 px 600: the heading of a
group of rows), `tag` (10.5 px 600: the word on a tag in a text), `state` (14 px 600: the title of a page that has nothing
to show), `ui-medium` (13 px 500: the words of a setting in a page), `field` (15 px: the field of the card), `mark` (the code font, 11 px 600) and `list-code`
(the code font, 12.5 px: code in the row of a list, and the text of a view with `line_numbers_from`, on the lines of a
file). `small-code` is the code font at 12 px, and `compare` the code font at 12.5 px on 21 px lines, for a compare view.
`digits` is `small` with digits of one width, for the times of a column (`Style::Digits`); like the italics of the
code it has no setting of its own. `Style::Time` (11.5 px, digits of one width) is how long ago at the end of a row, and
`Style::Sign` (9 px 700) the letters of a disc or a badge. `Style::Link` and `Style::LinkSmall` are words in a row that a
click runs something on: the `button` roles in the accent.

States: a block that a click runs something on gets the hover surface under the pointer (`Documents::hover`; a disabled
one does not, and the hover ends when the pointer leaves or a key is pressed); a row of a list gets the selection's
surface, quieter while its list has no focus (`sel-quiet`, a faded tint of the selection, for rows and text only, and
with the theme's 1 px `sel-quiet-ring`, which is clear except in high contrast); a closed folder that holds the active file
has a softer mark still (`sel-holds`);
`.disabled()` draws what the block holds in the disabled colour and a click runs nothing; `.dim()` draws it in the
theme's `faded` colour (on a selection, high contrast keeps the selection's ink) and it still works. A button has a surface (`control`, as a chip has) and a ring, a focused one the focus ring; an icon
button has no surface until the pointer is over it. A row's ring lies over its state surface. `.shows(State::..)`
draws a state for a picture of the kit. The scenes `kit-dark`, `kit-light` and `kit-hc` show each part in each state.
The scenes `file-<state>-<theme>` show the states of a file's tab (`binary`, `unreadable`, `deleted`, `empty`,
`loading`), and those of a file that changed under its text (`app/src/scene/disk.rs`).
A block's surface can have square lower corners (`.round_top`), a gradient to a second colour (`.gradient`) or a hairline
below it (`.rule_below`); a text can be crossed out (`.struck`). A card's hairline lies outside the card. `.mark_top`
draws a line 2 px high on the upper edge of a block, 10 px in from each side; `.mark_left` one 2 px wide on its left edge.

A window with two groups or more draws that line, in the accent colour, on the current tab of the group worked in last,
also when the focus is in a dock. No group has a ring. The group's model says it (`marked`, derived from the window's
`active_group` by the one writer of the models, `app/src/models/workbench.rs`).
The scenes `file-opening-<theme>` show a project's window that opens another one; `start-opening-<theme>` and
`start-opening-folder-<theme>` show the start page with a recent project, or a folder, on its way. The folder scenes press "Open folder…" as the user does, so that the focus is where the app leaves it.
The scenes `palette-composing-<theme>` and `explorer-composing-<theme>` show a field with composed text;
`explorer-dialog-<theme>` shows the notice of a second "Open folder…".
A scene fails when a part of the chrome could not be built: the picture would leave it out. `file-counts-dark` shows
errors and warnings in the status bar.
A window with no project shows only the hub there. While a tab's file is read, the file's words in the bar (line,
indent, encoding, line ending, language) keep their room and are not drawn (`unseen`), so no other part moves. An
`input` that is the head of its card (`head`) has no ring of its own, in any theme: the caret and the line under it
show where the keys are. A `text` with `cut` ends in an ellipsis where it does not fit; with `cut_middle` its middle
goes and its end stays, and with `cut_folder` (a path) the end of its folder goes and its last name stays whole. A block
with `stale` draws its marks as strong as the `stale` token says.
The `file-closed-<theme>` scenes show the soft mark of a closed folder that holds the active file.
The scenes `file-dark`, `file-light` and `file-hc` show a source file open in a tab; its text has colours when the grammars
are there. `goto-line-dark` is that window with quick open asking for a line. `file-dock-focus-dark`, `-light` and
`-hc` split the centre in two groups and put the focus in the Explorer's list: each group keeps its breadcrumb, and the
group worked in last has the line on its tab.

`app/tests/look.json` holds the numbers of named parts of the approved mockups, and `app/tests/scene.rs` compares the
placed blocks with them, 1 px off at most.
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
  `Default`, `Row`, `Tab`, `Chip`, `Field`, `Gutter` or `Inline`; `Level` (`InBuffer`, `Raised`, `Overlay`, `Modal`) is
  the look's elevation of a card. A modal card (the palette) has the theme's `r-modal`, `sh-modal` and ring width.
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
   (id 1) and one `Floating` layer per overlay or modal card (`Level::Overlay`, `Level::Modal`), which holds the card and everything inside it.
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
overscan each side are built. `scroll_to(b, anchor)` moves a list; `item_block(b, key)` is a row's block. A row that is
revealed before the list has a layout (`Layout::shows`) comes into view at the first one, and a row that is in view
there moves nothing.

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
  `props.pos` only: no scene, no damage, nothing laid out. The raster keeps the layer's scene and paints it at its
  position; the place that the layer left is painted again too.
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
An item whose clip changed is damaged where only one of the two clips lets it through. A frame in which a view scrolled
moves the picture first, and its damage is what differs after that (render-plan.md, "A scroll moves the picture").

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
- **A preview.** `Documents::show_preview(e, v, (text, parts), language)` shows what a paste of the text would give at the
  user's cursors, and changes nothing. Each frame draws it from a copy of the text with the change in it
  (`view/preview.rs`): the document, its journal, another view, a search and a screen reader never see it. The texts
  together take at most half of the view's rows; a longer one says how many lines are left out. The first row has the word
  "Preview" at its right, and a longer text of that row ends in dots before it; `number_preview(v)` puts the number of
  each text after the word, for several marked ones. A change of the text at
  another place moves it. After a change at its place `preview_touched` says so one time: the user looks again before the
  text goes in. `end_preview` ends it. `fitted(place, text, parts)` gives the text of each cursor with the indent of its
  line, for the preview and for the paste.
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
  `canvas(label, f)`, `room({ widths }, function(ui, room) … end, opts)` (`room.wide` in a formula is how many of the widths
  its place has reached), `when(cond, f)`, `button(cmd, obj)`, `icon_button(icon, label, cmd, obj)`,
  `shared { field = first value }` (one state for every instance of the document), `split(f)`, `stack(f)`, `view(v)`
  (with `read_only` and `decorate = { kind, set }` options), `excerpts(x)` and `minimap(v)`. A function where a value is expected is a formula; a string or a number is a
  static value; a table is the options (`hint`, `label`, `role`, `style`, `width`, `height`, `gap`, `focused`,
  `max_rows`, `drop`, `group`, a row's `free_room`, a card's `level`; a button's `small`, `words` and `rest_dot`; a ring's `ring_width`). Each build has its own `ui`: the outer one used inside a nested build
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
- **Show markup.** `Documents::markup_of(block, &[user_lua, builtin_lua])` says where a block's source is: the Luau
  module that defines its document, or, inside a `show`, the module that presents the shown type (`Markup::Luau`);
  Rust code has none (`Markup::Rust`). `Documents::override_stub(type)` writes a Luau module that overrides a type's
  look: it keeps the type's default command and menu and shows its text fields in a column. Loaded, a Luau
  `ui.present` wins over the Rust presentation, so the stub is a real start for an edit. The app opens the source as a
  tab (`ui.show-markup`, `app/src/markup.rs`).
- **The hover link.** A block that a Luau call built records the module and the line of that call (`Site`; the
  `Tree` holds the call being served while `lua::api::call` runs, and `Tree::add` stamps it). `Documents::site_of(block)`
  and `site_at(window, point)` name the line of a block and of the block under a point; `blocks_on(module, line)` names the
  blocks of a line. `Documents::link(blocks)` lights blocks: the frame draws each with an accent ring. The app's
  `hover_site(os, pointer)` and `link_source_line(module, line)` are the two directions for the markup pane. Every
  pointer move stores the line under the pointer (`App::hover_link`). The pane's view decorates a set of `LinkLine`
  items as `Deco::Link` (a whole-row background in the accent tint), and `Documents::hover_link(window, point, module,
  doc)` makes the item for the hovered block: its source line, held by anchors. A block that Rust code built has no
  line.
- **A streamed message.** `crates/ui/mynd/tests/samples/message.rs` is the agent message of the spec: a heading, one text
  block per paragraph (so a token changes only the last block and its damage is one line), a code block with Copy and
  Apply, and a status line that the producer sets when a block completes (an assistive technology hears a completed
  block, never a token). `tests/stream.rs` holds the two rows; `benches/ui_stream_tokens.rs` (at most 1 % of a core at
  120 Hz and 50 tokens a second) and `benches/ui_hour.rs` (heap, cells and blocks flat over sixty virtual minutes) are
  the measured gates; both run on the desktop with `cargo bench -p mynd --bench NAME`.
- **Why.** `Documents::why(e, block)` and `why_at(e, window, point)` answer with the chain of cells that drew a block: its
  own cell (`text`, `icon`, `rows`, …), then each cell that one read, down to model fields such as `File.name`. It
  reads `Engine::sources`, so it is the graph that drew the block, never a second record.

## Input, focus and the meaning

- **Pointer** (`Documents::pointer`). A press notes the block it hits. A primary click focuses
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
- **The focus of a window is "given" or "chosen".**
  - *Given:* `autofocus` put it there. It follows `autofocus` at each rebuild, also when its old block still exists.
  - *Chosen:* the user put it there (click, Tab, arrow, or a command of the user through `keys_to`). It stays on the
    same thing, or goes to `autofocus` as "given" where the rule already says that, or nowhere. It never moves to another
    thing by itself.
  - Any key that moves it, and a click, makes it "chosen". Enter or typing on a given focus makes it "chosen" too, so
    that a wait that starts there does not lose it.

  A given focus stays while an `autofocus` block still puts it on its block (a page can have more than one that asks: a
  row that waits, and the first recent row); when none does, it goes where the topmost document's first one puts it.
  When the part that holds it is built again (`switch`, `when`), it looks first for a block that asks inside the new
  part, and only then in the whole window: after an open fails, the keys are on the row that asked, not on the first one.
  **Enter acts on a given focus only when the user saw it there:** `Documents::shown` (the app calls it on `FrameDone`)
  records the block of the frame on the screen, and `Documents::focus_unseen` says that the focus moved since. The app
  then does nothing for Enter; a frame that moved the focus damages one pixel when nothing else changed. No timer.
  `autofocus` puts it on the first block inside it that does something with Enter (a press or a text field), and on the
  `ui.show` block itself only when nothing inside it does.
- **A chosen focus and a branch** (`switch`, `when`) that builds another arm while the focus is in it: it goes to (1) the
  one new block that is the same: the same kind, the same press command and the same object (the press's argument, else
  the list item's); a block with no press and no object is known by its `label`; a text view is the document and the tab
  it shows, so two texts are never the same block; else (2) where an `autofocus` block of the new arm puts it, as a given
  focus; else (3) nowhere. It is never "the first with a press" or "the only one", so an Enter that was meant for one
  thing never does another. A block that left a list (`each`) gives the focus to nothing too. A chosen focus that was
  lost this way stays nowhere until a click or Tab: a later `autofocus` block does not take it, and an overlay that opens
  and closes leaves it so. The focus that an overlay holds back follows a part that is built again under it, as the focus
  does. A closed document is not
  built again: its window's focus goes with it, and `autofocus` takes it again.
- **A command that takes the focused part away says where the focus goes** (`Documents::focus_view`: the text of a view,
  at the frame in which it is built; `App::keys_to`; `Documents::focus_field`: the field of a group, as the Explorer's
  filter does; `Documents::want_list`: the list of a group), in its own window only. While an overlay is open, only a
  part inside it gets them; one under it waits until the overlay closes. Close of a tab (the strip's button, "Cancel"
  of a file that is still read): when the tab had the focus, the text of the tab that is current then in the active
  group; with no tab, the window has no focus and `autofocus` takes it. Split: the text in the new active group. A drop of
  a tab or a split resize, and the markup beside (`ui.show-markup`): a text that had the focus keeps it; when a dropped
  tab covers it, the tab that is current in its group takes the keys. An open that
  the user asks for (quick open, the answer of "New file", an Explorer open, a recent row) gives the keys to the text of
  the tab it opens; a preview gives nothing. The answer of an open moves the keys only when they are where they were at
  the ask, or nowhere that the user put them (`Documents::keys_mark`, `keys_stayed`). A tab or part
  that goes by no command of the user moves nothing: the focus is nowhere, and Tab starts at the active group's text.
  There is no command yet that closes a group or hides a dock.
- **Keys** (`Documents::key`). Tab first, then the focused list (Down, Up, Home, End, Page Down, Page Up move the
  selection in the event, with no frame) or field (Backspace), then the keymap. `context_terms` gives the keymap's
  `when` the terms `focus` (the focus's object type) and `doc` (the document's name). A typed command runs with the
  focus's object.
- **The row of an item** (`ui.item_row`) and what stands in it take no focus: Tab stops at the list, and a press in the row
  is for the pointer. What it does needs a key at the list too.
- **Selection** (`select`, `selection`). A list's selection is an item key, so a resync keeps it. Lists of one
  `.group()` share one. An item that left the list is selected no more.
- **Fields** (`text_input`). A preedit is kept aside (`preedit(b)`), drawn underlined after the value with the input
  method's caret in it (byte offsets; none shows when it hides it, and a range that is not between two characters puts it
  at the end). A composed text longer than the field moves to the left so that the caret shows. It is never written to the state; a commit appends to
  the state; a surrounding delete removes chars before the cursor (at the field's end).
- **A list that gives its letters** (`letters_to_field`). What is typed or composed while the list has the focus goes to
  the end of the field of its group, and the focus goes there too; Backspace takes the last character off in the same
  way. A blank does nothing in the list. `text_target(window)` is the block that gets what is typed: the input method
  is told of that field already while the list has the focus, so the first composed letter is not lost.
- **A choice** (`Ui::choice`) is one stop of Tab. Its parts take no focus: a click on one runs its command and gives the
  focus to the choice. `choice_step(window, back)` gives the command of the part beside the one that is on; it stops at
  the ends. The model says which part is on, so the choice changes when the command did its work.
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

## The agent API

An agent sees the UI as the user does: typed objects and their commands, never pixels. `mynd::agent` holds it.

- **Panes** (`Documents::panes`). The open documents with a number, a document name, a window and whether the focus is in
  them.
- **Read** (`Documents::read(e, pane, rows)`). A pane's text, line by line. A presentation is one line, `[File main.rs]`,
  and has a mark: its line, its label, its address (pane and block) and its object (type and key). Rows cut the lines.
- **Commands** (`Documents::commands_of`). The menu of an object's type, the default first, less every command the
  agent's `Grants` do not allow. A grant is a command id, or `family.*`. The grants come with each call; the editor
  keeps no list of its own.
- **Run** (`Documents::agent_run`). Runs a command on objects as `Origin::Agent(n)`. A command that is not granted is
  refused before anything is looked up. A key of an object that is gone, or of another type, names nothing.
- **Subscriptions** (`subscribe`, `poll`, `unsubscribe`). A poll gives summaries: counts of the splices of each
  collection in the pane (inserted, removed, moved, or a restart with the length), the focus coming and going, the
  objects shown and gone, and the commands that ran. Never the rows: only data crosses, and an agent asks for the rows it
  wants with `read`.
- **What only the user may read.** `user_only()` on a block takes it and all that it holds out of `read` and out of the
  subscriptions: an agent gets one line that says so. `Commands::user_only()` does the same for a type: no key names an
  object of it, so no command runs on one. The Clipboard view has both.

The app serves them as the `bod` commands `ui.panes`, `ui.read`, `ui.commands`, `ui.run`, `ui.subscribe`, `ui.poll` and
`ui.unsubscribe`, all with the `Agent` exposure (`App::agent_ui`). Over the wire, the hub's tool `work op=ui_call`
(`holl::ui_agent`) first checks the matrix for the calling session: the row `ui.read` gates the reads, the row
`ui.run` gates `ui.commands` and `ui.run` (see the matrix in [coordination](coordination.md)). A call that a row refuses
gets the typed refusal, or waits on its card, and never reaches an editor. A call that it allows is sent as `ui-call` to
the editor of the session (one with a view of its conversation or that shows its entries; the session keeps it, see
[the list of agents](agents-panel.md), "An agent's call to the editor"), with the grant `*` for `ui.run` and
none for a read, and its `ui/answered` is waited for at most 5 s. A session that no editor shows is told that no editor
is attached; another editor never hears of the call, and only the editor that got a call can answer it.

The hub does not judge the answer by your deny list: it does not know which files a pane shows. No editor in this tree
answers `ui-call`. An editor that does must leave every pane of a denied file out of its answer, and give no answer when
it cannot ask the list.

**For extensions** the WIT interface `ui` (`crates/ext/mal/drgnx.wit`) lets an extension declare a model type
(`register-type`: a name and typed fields), make an object of it (the resource `model`) and patch it with one version
per `patch` call, show a document (`show`) and read a pane (`read`). There is no row type: a list on screen is a
document over models. A script's patch is applied at once; a component's waits for the next frame
(`Editor::apply_queued_patches`). Types are the extension's own (`<extension>.<type>`). `sattr::editor::UiSurface` is
what the editor's owner of the UI implements.

## The index controls and the start page

Two documents hold no place of their own; the view that shows them embeds them with `ui.embed(name, object...)`, which
passes the objects as the embedded document's arguments (a wrong type shows its error in the view's place).

- **`index`** (`app/chrome/index.luau`) is opened on `Controls` (`app/src/index.rs`). `Held` is the one store of the index's
  typed state, and `Held::accept` and `Held::clear` write `Controls` in the same step (a write-through view, never a
  source). The reason is `why_words(PauseWhy)`: an exhaustive match, so a new reason cannot go unsaid; the hub's own text
  is shown beside it as a detail. The buttons are the commands of the palette (`index.*`); `App::press` runs them, and
  `index.delete` still asks (`spurn`). The Search view shows the document above its results.
- **An open on its way.** `Opens` (`app/src/open.rs`) is the one owner of the open requests: a window waits for one at
  most. `Opens::on_its_way` says what a window waits for; `sync_chrome` puts it in that window's status bar
  (`StatusBar.opening`), or on its start page (`WindowView.opening_row` and `.opening`). It says it only after a frame
  drawn after the ask was shown (the window's `FrameDone`, `App::say_waits`), so a fast open shows no words; an ask that
  changes no pixel damages one pixel of the content layer, so that the compositor answers. The waiting row has the press
  `open.cancel`, so Enter on it cancels, and the focus stays on the row that asked. A held key runs nothing.
- **Looks** (`app/src/looks.rs`, `App::asks`). Each open and each read of a tab's file is a look of its own, on a thread of its own:
  no ask joins another look, so a new ask is never behind one that hangs. A look that nobody waits for any more (a newer
  ask of the window or the tab, "Cancel", a closed window or tab) is abandoned. Only abandoned looks that still run are
  counted, with 32 for the app (`MOST_ABANDONED`): at that number a new ask waits until one ends, and says so. The notice
  "… has not started" has one owner (`App::say_held`): it is there while the window has a look that is held, and no
  longer. A look that ends with no answer (a panic, a thread that cannot start) ends its wait with an error. The app does
  not wait for a look to end: the last window closes and the app ends.
- **`welcome`** (`app/chrome/welcome.luau`) is opened on `Start` (`app/src/start.rs`). `Welcome::sync` is the one writer of
  the `Start` model and its `Recent` rows; its inputs are the recent list (the file `recent.toml` stays the store; the page
  uses the same rule, `start::after`, to keep its copy in the step that opens a project, and `App::check_recent` marks the
  folders that are no folder) and whether the app has a project. The window's centre embeds the document while it has
  none (`WindowView.welcome`, `window.luau`). A row is a presentation of `Recent`; its command `welcome.open-recent` says
  which row, and the run loop's `App::run_start` opens the project, because a click has no blocking token. The keys `1`
  to `9` open the rows ([key dispatch](#key-dispatch)): only a row that the frame on the screen has at that place, as
  Enter acts only on what was seen. The keys of a row whose wait ended go back to its folder, not to its place
  (`Views` holds the folder). The first recent project, else the first action, has the
  `autofocus` of mynd: the page's first frame gives it the focus and its ring.
- **The card of the search field** (`app/src/palette.rs`, a document in Rust) opens over the window as a root of its own
  (`ChromeDocs::open_palette`). `Models` is the one owner of its page, its rows and its mark. `palette/groups.rs` makes the
  rows from the registry (`bod::Group`), the recent files, the hub's files and the typed text; `palette/find.rs` says how
  well a name fits a text; `palette/page.rs` draws them, in two lists, in one, or as what was found. The rows are made
  again when the text, the page or an answer changes. The field has the keys as long as the card is open, and
  `App::card_key` moves the mark. What the user chose waits until `App::run_palette` takes it after the step. A command
  with a required `path` lights the files (`Documents::pick("File")`).

### Key dispatch

`ShellEvent::Key` becomes a `mynd::KeyEvent` at the edge (`KeyEvent::from_skel`); `App::step` queues it, and the run loop
does the work with the blocking token (`App::run_keys`, `App::key`). A key goes: the open menu of its window, which takes
them all; the second key of a chord that waits; the card of the search field (Esc, the arrows, Enter); a Clipboard view that has the keys (`App::clip_key`, [clipboard.md](clipboard.md)); a file's view that
has the focus (its keys of the keymap, then a typed character); Left and Right in a choice that has the focus
(`Documents::choice_step`); the documents
(`Documents::key`: Tab, a list's keys, a field's Backspace, a field's Up, Down and Enter in a list's group), the keymap
(`keys::default_keymap`, the profile `vscode`; `App::run_id` is the one place that knows which handler a command id has),
Enter on the focused block's `press` (`Documents::focus_press`), `1` to `9` on the start page, and last a character as the
text of a focused field, or of the field of a list with `letters_to_field`. A list key, Enter and the wheel first bring a
filtered or sorted list up to date (`AnyList::pull`): they act on the rows of the text as it is now, also when no frame
ran since it changed. The focus state is mynd's: a selected row of a list has a surface, and the focus ring when its list
(or a field of its group) has the focus; a focused block with a `press` has the ring. A block with `autofocus` takes the
focus of a window that has none (not of one whose focused block is gone; see Focus).

## The window, its frames and the pointer

The window starts at 1440 x 900 logical px, the size of the approved look. When the compositor leaves the size to the
window and sends bounds (`xdg_toplevel.configure_bounds`), the shell cuts that size to them in the first configure.

A window draws its next frame only when the last one is done with, and when it has a free buffer to paint into. It is in
flight from the submit to the raster until the run loop commits the picture (render-plan.md, "In the editor", has the states
of a buffer). A buffer that the shell refuses for another reason than "none is free" is an error in the log; at the first
frame the editor ends with it. `Window::commit` says whether the commit asked the compositor for a frame callback: a commit
with damage does, a commit with none (a configure that changed nothing) does not. The app gets that answer with
`App::committed`. Without a callback the window is free at once. With one, it is free when the callback comes: the shell's
pacer then posts `FRAME_READY`, and the run loop passes it on only when `window_ready` says that the window may draw. A
`FRAME_READY` can also say that a commit is owed: the run loop then sends a bare commit (`present_bare`). That is how a
window asks again for a callback that the compositor never answers, after a configure. The answer to the first callback
still frees the window: it can cross the second ask on its way. Presentation feedback
(`FrameDone`) is statistics and the first-presented trace: a compositor may discard it or have no `wp_presentation`. The
editor does not reconnect today: `DISCONNECTED` ends it. No timer takes part.

A frame acks the configure that it was drawn for. A configure that arrives while the raster composes is acked by the next
frame.

A button record carries the pointer's place, as an enter and a motion do (`skel::event::PointerEv`). Wayland's button
event has no place, so the shell's reader adds the latest one.

The pointer has three units, and `kvardi` converts between them:

- `kvardi::DevicePos`: device px, what the shell gives (`PointerEv::at`);
- `kvardi::WindowPos`: the window's logical px before the zoom, what the app keeps. `App::step` converts to it, and
  nothing else reads the shell's numbers. It stays true when the window moves to a display of another scale;
- the documents' logical px (`Lp`): `Scale::lp_at` gives the place of the device pixel that the pointer is in. A
  rectangle that is painted over that pixel holds the place, so what is under the pointer is what is painted there,
  at any scale (the compositor gives it in 120ths) and any zoom.

Drags of tabs and dividers work in device px, on the card rectangles as they are painted. A scroll bar's thumb is held
by its painted place. A touchpad's distance is in window px; two presses are one gesture when they are at most 4 window
px apart.

### The shape of the pointer

A view says nothing of the pointer's shape. `App::pointer_shape` (`app/src/pointer.rs`) is the one place that decides it,
and it keeps nothing: the shape follows from what the last built frame has at the pointer. The first rule that fits wins:

| What | Shape |
|---|---|
| A held divider, wherever the pointer is | resize, along its axis |
| An edge or a corner of the window (below) | resize, along it |
| A held selection of text | text |
| A held tab or scroll bar's thumb | default |
| A divider between cards (`smidja`'s 2 px of slack too), when neither the card of the search field nor the list of projects is over the window | resize, east-west or north-south |
| The text of a file's view, or a field (`mynd::Under::Text`) | text |
| Words with `Style::Link` or `Style::LinkSmall` and a `press` (`Under::Link`) | pointer |
| All the rest: rows, buttons, tabs, line numbers, a scroll bar, text that is only shown, a disabled part | default |

`Documents::under` reads the block tree, so a new view gets the right shape with no line of its own. A new kind of block
that takes a text cursor is one line there.

The run loop asks at two times. After the events of a step, when one of them was the pointer's, the shape goes out before
the turn and before any frame. At the end of each step it is asked again: a scroll, a closed tab, the palette or a moved
divider changes what is under a pointer that stays still. The shell drops a shape that the desktop shows already
(`window_set_cursor` compares the enter serial, the shape and the scale), so a pointer that moves over one text sends
nothing. There is no timer.

A new enter has no shape on Wayland until the client says one: the desktop shows the shape of the surface before. The
shell's reader thread therefore sends the default shape at the enter, with no wait for the UI thread, and the UI thread's
shape follows it. A desktop without `wp_cursor_shape_v1` gets the UI thread's shape only, from the Xcursor theme.

### The window's own frame

The desktop draws no frame on Wayland, so the app has one (`app/src/window_frame.rs`). The app only finds the place of a
press. The desktop does the rest: it takes the pointer, and the app sees no more of the gesture (`Held::Given`).

- **The edges.** The band is 6 logical px wide, inside the window: the room between its edge and the cards, so it lies over
  no scroll bar. A corner reaches 16 px along both of its edges. A block with a `press` in the band keeps its press. A
  maximised window and one with the full screen have no band, and a tiled one has none at the edges where it is tiled.
- **The title row.** Its tags say what a place in it is: `title` is the row, and what is free of it moves the window after
  the distance that a tab needs too. `title-name` and `title-search` are buttons that move the window as well: a press that
  moves opens nothing. A block with another tag or a `press` keeps its press.
- **A double click** (the rule for a word: 500 ms, 4 px) on what is free runs `window.maximise`. On the name and the icon
  the second press does nothing, because the first one opened something. The right button asks for the desktop's menu on what is free, and on the project's name
  it opens the name's own menu.
- **The title** that the desktop shows is `main.rs, aurora`. `App::sync_titles` is its one writer and asks the desktop only
  for a change. Only a file's name goes into it, because the title of another tab can be a text that the user copied.

Each request goes out with the serial of the press that is held (`skel`), in the turn after the event. A press that ended
before that asks for nothing.

On macOS the system's title bar moves the window, and the shell's own band at the edges has its cursors
(`crates/ui/skel/src/macos/resize.rs`).

### The list of projects

`app/src/projects.rs` is the card under the project's name. Its rows are the start page's objects (`start::Recent`): one
list, one writer, one check of the folders, one command. A command that runs closes the list, except those of the focus and
the zoom.

A window has one layer at most: the list, the card of the search field, the drawer of the agents or the small list of the
Clipboard. `App::lay_over` is the only way to open one, and it closes the one that was there. `App::covered` says that the
keys and the presses are not for the window.

### The menus

A window has one menu at most, over its layer; the layer stays. `app/src/menus` owns it:

- `at.rs` says what is under a place or has the keys, as a `Target`. A target is what stays the same while the menu is open:
  a view and an anchor, a tab, a path, the id of a piece, a step or an agent. It is never "the selected one".
- `rows.rs` has the rows of each target, with why one cannot run (`App::rows_on`), and `ACTS`, the one table of what a
  command does on a target. A command with no act for a place has no row there, so a new row needs one line in both. The
  rows are asked for again when one runs, and at the end of each step: the menu closes with its thing.
- `place.rs` puts the menu 2 px beside the pointer: right and below, left and below, right and above, or left and above, 8 px
  from the window's edges. It covers the pointer in no window, and no red row is within 26 px of it when there is another
  place.
- `mod.rs` is the one writer of the open menu, its mark and its keys. The secondary button opens it when it goes down. Its
  release runs a row only 26 px or more from there, on a row that did not lie under the pointer, and never a red one.

The keys and the presses of one window reach its own menu only. What the pointer asks waits with the keys (`Input::Menu`),
because a menu needs the width of its texts. The kit's `Documents::mark_menu` draws the thing that
the menu is about: a row of any list, or a tab, has the quiet tint and a line, selected or not, from the pointer and from the keys.
A text, a part of the title row and a part of the status bar have no such mark.
The page "Here" of the card has the rows of the same table (`App::here_rows`).

The scenes `menu-<state>-<theme>` show a menu over a text (`text`; `off` in a file that is read only, `offkey` with the mark
on a row that is off), a file, a folder, a tab, at the lower edge (`edge`), from the keys (`keyboard`), over a piece and over
an agent in the drawer, over the numbers of the lines (`lines`), the path, the project's name, the status bar, a notice and a
text field; `history-menu-<theme>` shows the one of a step. The scenes `card-<state>-<theme>` show the card in windows of
`400` to `1920` px, on each group (`file` to `help`, and `all`), with a text (`typed`, `typedfile`), with two tiles (`tiles`) and in a low window (`low`).

## The window bench

The bench driver `app/benches/ui/ui_scene.rs` runs the real editor against `ritari` (the test compositor) and a scene file
from `app/benches/ui/scenes/`. A line of a scene is a `ritari` control command (an object with `cmd`, sent as it is) or one
of four steps of the driver: `{"wait_frames": N}`, `{"repeat": N, "every_frames": 1, "do": [...]}`,
`{"measure": "wakeups", "secs": S}` and `{"expect": {"measure": "wakeups", "at_most": N}}`. A line that starts with `#` is a
note. `ui_idle` holds the editor's wakeups at 0 while it is focused, unfocused and hidden; `ui_scroll_120` scrolls the
Explorer of a 100,000-file project for 600 frames; `ui_scroll_text_120` scrolls the text of a 100,000-line source file for
600 frames. The driver counts frames from `ritari`'s commit log and never sleeps.

The time of one picture is in the rows `perf::scroll_p99_under_8_3ms_at_4k` and `perf::ui_thread_work_per_scroll_frame_under_2ms`
(`app/tests/perf.rs`, `#[ignore]`: a quiet desktop). They go the whole way: the command, the frame, the raster, which paints
into the window's buffer, and the commit on a `ritari` display. Each prints the middle and the 99th percentile of each part,
the pictures that miss a vblank at 120 Hz, and the counts of the last picture (`glitnir::prim::Work`).
`perf::more_threads_paint_a_picture_sooner_at_4k` says the raster's time with 1, 2, 4 and 8 threads, for a scroll of one line
and for a jump of the scroll bar.

## The project of a part

The editor holds the open projects by their root (`OpenProjects`, `app/src/project.rs`). `OpenProjects::show_in` is
the one writer of the root that a window shows. To open a project changes the window that asks, and no other window
(with a folder that was looked for, every window that looked for it). A new window shows the project that was asked for
last. A project stays held while a window shows it. A part that still holds one state for one project shows the one that
was asked for last (`OpenProjects::shown`; task:bl-89p7a). A part takes its root in one of two ways, and never from a
root of the whole app:

- **From the window**, when the part acts for a window: a command, a menu, a chooser, a panel. It calls
  `App::project_at(os)`; a window whose folder is still looked for has none.
- **From the thing**, when the part acts for a file, a tab or a session: `OpenProjects::holding(path)` gives the held
  project that the path is in. The window that shows the thing may show another project.

Example: `history.open-project` in window OS asks `self.project_at(os)` for the project whose history it shows. A copy
from a file takes the project of the piece from the file (`App::project_of`, which asks `holding`), not from the window
that the user looks at.

What a side view holds is split the same way. To the **window** belong the scroll, the selection, the open folders, the
text of a filter and the status line. To the **project** belong the files, the Git state, the breakpoints and the debug
sessions, and the state of the index. Two windows of one project show the same Git state, each with its own scroll and
selection.

The name of a side view's document comes from `SideView` (`app/src/side.rs`), from the kind of the view and the
window's place in the layout; no code builds it by hand. The first window keeps the bare name (`explorer`,
`source-control`, `run-debug`, `index`, `work`); another window's own document is `name@place`. The place is kept over
a restart, the number of the OS window is not. A part that registers a document for each window adds its kind to
`PER_WINDOW`, and a closed window drops those documents. Names of lists and fields inside a document do not change:
they are already looked up with the window.

The agents keep one feed of rows for each open project: a panel and the form of a new agent read the one of their
window, and an agent is found by its session in all of them. Work keeps the tasks of each project the same way; each
window has the `work` view of its own, and a Work tab shows the project of its window.

When a window goes to another project, `App::open_agents` is told which windows changed: only their conversations,
start forms, pages of earlier conversations and Work selections let go of what was of the project before. A feed, a
draft and what the hub said of a project go when no window holds that project any more.

The read of the index and the branch are held for each project that a window shows (`app/src/project_state.rs`), and
no project that no window shows has a state. The question about languages, the packs that are not asked about and the
files whose text is not saved are kept by the root too. A status line says the project of its window.

The errors and warnings of a status line and of their list, the Clipboard view, what a project turns off on the
extensions page and the list of projects are of the project of their window. A card for a folder that is gone stands in
the Explorers of that folder only.

`OpenProjects::shown`, the project that was asked for last, is for a thing that no window and no file give a project: a
window that is just made, a start with no window yet, a made picture. It is never the project of a window that is there.

## The document host

A dock or a pane shows a view with `ui.embed(name)` (Rust: `Ui::embed`). It builds the blocks of the document `name` at
that place in the host's tree, so the view's cells and named states belong to the host. A name that no document has, or
documents that embed one another more than eight deep, is an error. A view's document holds its own objects: the
`explorer` document is made again with each Explorer and takes no arguments. A view has its own head, so the dock shows
none above it. With no project open the Explorer and the Agent have no card. An unfolded Agent card of a project with no
agent shows the empty state of the design (the `agents` document in `app/src/views.rs`).

The left dock shows the view that its active place declares (`Decl::Place.view`; the `files` place declares `explorer`).
`WindowView.left_view` is that name, and `left_gen` counts the times the view's objects were made again. The `window`
document keys the dock's body on both, so a new Explorer builds the dock body again and nothing else.

## The Explorer

The Explorer shows the open project's folders as one windowed list of `File` rows (`app/src/explorer.rs`). The
listing of a folder is the hub's (`explorer/list`, see hub.md); the editor holds only what it shows.

- **One owner.** `Explorer` keeps, for each open or kept folder, one `Listed` state: `Loading`, `Ready` (the entries and
  how many the folder holds) or `Failed` (the hub's reason). `Explorer::sync` is the only writer of the `List<File>` that
  the `explorer` document reads. One `File` model is used for files, folders and the notes that say a state.
  New rows that stand together go into the list as one splice (`models::order`), so a folder of thousands of rows that
  opens costs one pass over the list.
- **Names that are not UTF-8.** The hub sends a name as path text (hub.md, "The Explorer's listing"). `File::path`,
  `Ref::File`, the `path` argument of `file.open`, `project.open` and `project.forget-recent`, and a `path` of
  `recent.toml` hold such text: decode it (`runstav::path_text::decode`) before it is a path, and encode a path
  (`encode`) before it goes into one of them. A row, a filter and a tab's title see the name as it is shown, with U+FFFD
  for each byte that is not UTF-8.
- **Git marks and windows.** The editor has one Explorer for its project, so one listing and one watch of each folder:
  every window shows the same marks, and closing one window ends no watch.
- **Fresh.** A folder is listed with `watch`. The hub tells every change of a watched folder on the bus store
  `explorer` (delta kind `folders`), and the editor lists that folder again; the old rows stay until the new listing
  comes. A resync of the store lists every folder again, which also puts the watches back after a redial. A closed folder
  stays listed and watched, up to 64 of them (`KEPT`); the oldest past that is dropped and its watch ends.
- **States in place.** A loading folder shows grey bars where its rows will be, an empty one `This folder is empty.`,
  and one the hub could not read a box with the reason and "Copy path" (a listing that fails after one that did not
  keeps the old rows). A folder with more entries than one window shows how many are left.
- **Compact folders.** An open folder whose only entry is a folder shares its row (`src/app`).
- **The head, shared.** `app/src/views.rs` holds what every view of the left dock and the panes reads the same way: the
  `Head` model (the card's title row with the view's name, the "Changed" chip, "Listing…", the buttons, the filter field with its count, the
  hub-away note), `away_text` (the hub link's typed state as one sentence: `Hub not connected: no hub is running.`),
  `matches` (the filter's rule: the query is in the name, without regard to case) and `count_line` (`5 of 9,412`). A list
  that a filter or the chip leaves empty says so in `Head::none` (`No file matches.`): words, not a row, so no key or
  click goes there. The
  Explorer's `sync` is the one writer of its `Head`; the Search view and the index controls read the same words.
- **Filter and "Changed".** `App::explorer_filter` takes the typed text (the focus's key routing calls it; Esc is the empty
  text). A filter or the chip narrows the rows; a folder whose listing is here opens to show what it holds that passes, and
  one that holds none leaves. The count is of the folders listed (open or kept), never of the whole tree: the hub lists
  only those.
- **Whole folders.** A folder with more entries than one window (5,000) shows `N more. Filter to find one or show all.`;
  `file.show-all` lists it again with the method's most (20,000).
- **States.** The first listing is three bars (one for a folder), with no animation: nothing moves while nothing changes.
  An empty project is the kit's empty state with its two actions (`file.new`, `file.open-folder`). A hub that is away
  shows a chip and a notice under the head; the rows stay, their git marks weaker (`stale`), and the status bar says
  nothing about the index.
- **Keys.** `explorer.focus` shows the left dock of its window and gives the keys to its list; it has no key binding.
- **Clicks.** A click on a row runs `file.preview` through `App::press`; the head's buttons and the empty state's buttons
  run `explorer.filter`, `explorer.toggle-changed`, `file.new`, `file.open-folder` and `file.show-all`. What asks the
  disk or the window (new file, open folder, rename, move) waits as an intent; `App::do_intents` runs it in the same
  step.
- **Commands.** A click runs `file.preview`: a file goes to the preview tab, a folder opens or closes. `file.open` is the
  command of a double click (a tab of its own, focused); `mynd` has no double click, so the viewer pane that owns the
  gesture runs it. `file.reveal`, `file.rename`, `file.copy-path` and `file.move` (a row dropped on a folder) ask the
  app: the typed commands only write to an outbox, because a change of the disk is not a model's transaction. The editor
  cannot do these four yet, and says so. `explorer.collapse-all` is a palette command.
- **The file chooser.** `skel::dialog` asks the desktop's own chooser (the portal's FileChooser on Linux): one typed
  request (`Ask`) with one typed answer (chosen, cancelled, unavailable with the reason). `app::chooser` owns the open
  requests, one for each window: the run loop takes it, asks for the window's `xdg_foreign` handle and awaits the chooser on the work
  pool; the answer is a message. `window_export` never waits: while the compositor has not answered, the run loop keeps
  the request and asks again after the next events (the answer wakes it; the `sync` sent after the export says when no
  handle will come). A window that closes ends its request. A second ask
  while the window has one open is a notice under its command (the portal cannot raise the open dialog from the editor).
- **Input methods.** `App::step` queues `Preedit`, `CommitText` and `DeleteSurrounding` with the keys. `App::turn` reads
  the texts through `Desktop::text` (`ShellBackend::take_text`) and gives them to the focused field. At the end of the
  turn `App::sync_text_input` tells the shell which field may compose: the field's text (`text_surrounding`, never
  logged), its caret in surface pixels as the last frame drew it (`text_cursor`), then `text_input`; later only the
  changes. When the focus leaves the field or the window closes, the composition ends and the field's preedit goes, and
  what still arrives for it is dropped. The shell numbers each field it turns on and puts the number in the
  field's records: a record posted under the old field and read after the focus moved reaches no field. `skel` enables again by itself at each keyboard enter. It applies an answer
  of the input method that crossed a newer request, and drops one from before the field's `enable`. The text goes with
  its change cause: `InputMethod` when only the input method changed it. A delete counts bytes of
  UTF-8; a field's cursor is at its end. A field keeps the preedit out of its value. A file's view that has the focus takes the
  same three through `App::view_input`; the text that the input method gets is a part around its cursor.
- **No file work on the frame thread.** An open (`App::open_path`, a command, a recent row, the chooser's folder) is a
  look of its own (above). `app::open` owns the requests: a window waits for one at most, a newer request ends the
  older one, and the answer of a look that nobody waits for changes nothing and tells nothing. `project.forget-recent` and the write of the recent list are jobs of `App::io`, one at a time, and each tells
  what the file holds, so the start page follows the file. A pressed row of the page is its folder from the press on.
  Each recent folder has at most one look under way, on a thread of its own, which nothing waits for, and an answer of
  its own (`Msg::Gone`): a folder that hangs hides nothing about the others and costs one thread. A check that is asked
  meanwhile looks once more after that answer, so the answers for one folder come in order (`Welcome` holds the looks). A new file is made by `App::io`, so on a
  mount that hangs it holds the jobs behind it. Only the start of the editor, before its first window, reads on the UI
  thread (`App::open_now`).
- **A window's words are its own.** `Chrome` has a title row, a status bar and a breadcrumb for each window, so the
  file's words and the maximise button are that window's. The file that a window shows is the one of the centre group
  worked in last, also with the focus in a dock; when that group has no tab, of its first group
  (`app::nav::shown_tab`); never a file of another window. Each centre group has a breadcrumb of its own active tab,
  whatever has the focus (`Chrome::sync_groups`, by the group's id), and a strip over its text when the file changed, so the text of two groups starts at one height; the
  ring of a split is where the focus is. The
  selection that lists of one group share (`Documents::select_in_group`) is one for each window. The rows of the
  Explorer are one list for the project, so a closed folder is marked for the file of any window.
- A dock's card says which region it is (its `tag`, `left` or `right`), and the drag of a divider reads that and never
  what the card shows.
- The hub link has one owner for the documents, the cell `models::hub::Link`, and `Msg::Hub` is its one writer. Every
  word about the hub (the status segment, the away line) comes from `Now::words`. The last dial failure stays while the
  link dials again, so the line stays until the hub answers.
- A pointer and a focus have one path, in `mynd`: `Documents::click_focus` sets the focus and the selection of a click,
  and `press_at` gives its command. An overlay (`Documents::open_overlay`) keeps the pointer and Tab inside it and gives
  the focus back when it closes; the palette is one, and a click outside closes it and runs nothing below.
- A user's command has one door, `App::run_id` (the palette's choice, a chord, a click). A command that fails is one
  notice and never an error of the run loop. A command is `Exposure::Palette` only when the app runs it with no
  argument, or with a `path` that the palette's pick gives.
