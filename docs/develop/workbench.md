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
