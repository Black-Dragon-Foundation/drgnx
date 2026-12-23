# The workbench store

The workbench (windows, groups, tabs, regions, focus, selection, overlays) has one store: the `tafl` models of
`app/src/models/workbench.rs`. The one writer is the app's step: `Models::write` writes the changes of one intent in
one write transaction. `smidja` is functions over that data (see [the dock](../kit/dock.md)); it holds no state.

| State | Store | Writer | How a document reads it |
|---|---|---|---|
| the workbench | the models (`Workbench`, `Window`, `Group`, `Tab`) | `Models::write`, from one `transact` | a model's field, or `Group.tabs` for a strip |
| the hub link | a cell, `models::hub::Link` | `App::poll_hub` | the cell |
| the index of the open project | a cell, `index::Held` | `App::poll_hub` (it drops a read that is older) | the cell |
| the notices | `tidindi::Notices` | `tidindi` | a window of it, `models::notices::Rows`, rebuilt when `Notices::version` moves |

A field that no document reads is kept whole in a `Keep<T>` field of its model, once. There is no copy of any state.
A `NoticeRow` is a view of one notice that nothing edits; there is no `Notice` model.

## An intent

```text
snap = models.snapshot(engine)            // a formula over the models
(answer, changes) = transact(&snap, |d| …) // a working copy: the changes it made
models.write(engine, &snap, &changes)      // one write transaction
```

`sim` runs random intents through this path in `app/tests/models.rs`, and W1–W10 hold after every step.

More state, each with one owner:

| State | Store | Writer |
|---|---|---|
| the chrome's view objects (title row, status bar, breadcrumb, dock headers) | `models::chrome::Chrome` | `Chrome::sync` |
| each window's view (regions, widths, the centre's tree) | `models::view::Views` | `Views::sync` |
| an override part's source | the user's file in the `chrome` folder | the user, and `chrome.reset` (it moves the file aside) |

A centre tree is a slab of its own in the engine. When the tree is replaced, its slab is dropped with it, so a long
session does not grow the engine's cells.

## One drawing path

`App` has one `mynd::Documents`. Each OS window has a `window` document (Luau, `app/chrome/window.luau`) and a
`notices` document. A frame is `Documents::frame` for those two; there is no second drawing path, and `drgnx scene` calls
the same function. The parts of the chrome are Luau files in `app/chrome/`, compiled into the binary
(`app::chrome::PARTS`). Two Luau states hold them: `Builtin` runs the shipped sources, and `User` runs the override files
of the user's `chrome` folder ([customising the window](../guide/customising.md)). A part that `User` defines replaces the
shipped part of the same name. `ChromeDocs` is the one owner of which definition a part has.

A load runs a check first (`ChromeDocs::probe`): a scratch `tafl` engine, `Documents` and Luau state of its own, the part
built once on an empty model, inside `Lua::bounded` (250 ms of CPU time). The whole scratch is dropped after the check,
so no load leaves a cell in the app's engine. The check refuses a part that does not build, runs too long or has an icon
button with no name. A build that fails later (`build_later`, a branch or a presentation) cannot raise an error to the
caller, so it adds a line to the Luau state's problem list; `App::commit` hands the list to `ChromeDocs::report_problems`,
which posts one notice per problem. A button with no name gets the title of its command (`bod`).

An OS window's size is the workbench window's size (`App::step` runs `resize_workbench` on a configure that changes it), so
the docks fold and unfold by the one rule of `smidja::fold`. The right dock folds when the centre would be under 760 px,
so the look's 1440 px window shows its three cards.

## Clicks and drags

A button in a document carries a `bod` command and an object. A click is `Documents::hit`, then the command of the hit
button, run as the user. There is no table of chrome elements.

A drag (`app/src/drag.rs`) starts at a press. `App` builds what is under the pointer from the documents' last frame
(`smidja::Over`: group, tab, zone) and where the cards are (`smidja::Cards`). `smidja::Drag` holds the rules and gives
one command at the end (`DropCommand`); a divider resize applies live, once per move. The command runs as one intent.

## Work off the UI thread

The UI thread never waits for the disk. The recent list, the render plan's cost model and the update notice are read or
written by jobs on the engine's work pool (`app::background::Background`). A job's result reaches the UI thread as a
message (`Msg`) or a notice. The jobs go into one queue. One consumer task on the pool takes them in the order they were
sent and awaits each on the files' blocking class (`saman::blocking::FS`) before it takes the next. So the jobs run in
order, each job gets the class's `&Blocking` token, and the pool's worker never blocks on the disk. `flush` waits for
the consumer task, which ends only when the queue is empty. Tests hold the worker with a latch and check that the call returns
(`app/tests/pool_io.rs`).

## Jump to a group

`Draft::jump_start` shows the letter cards: one `OverlayKind::Jump` overlay, which is modal (a second start replaces it,
and it takes the focus like a palette). `Draft::jump_letters` gives each group of the window a letter, `a` to `z`, in the
reading order of `Draft::groups`. `Draft::jump_to(w, letter, origin)` closes the cards and focuses that group; a letter
no group has is refused, and the cards and the focus stay. The jump is a user intent: a program origin is refused, as
for every focus change.

`OverlayKind::Sheet` is a modal sheet over the window (the About sheet). It follows the rule of every modal overlay: at
most one at a time, focus taken, Esc returns to the focus recorded when it opened.

## Proxies in Luau

A model object, a list and a state reach Luau as proxies. The Luau state keeps a slot for each object a proxy names. A
sweep frees the slots that no live proxy names: it runs after a full collection, when the proxies made since the last
sweep reach twice the proxies alive. So touching many objects one after the other does not grow the state.
