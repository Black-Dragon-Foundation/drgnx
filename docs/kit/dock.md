# The dock (`smidja`)

`smidja` is the kit's dock: windows with a left side, a center of groups and tabs, a side panel, a bottom panel,
focus, selection, overlays, presets and a saved layout. It knows nothing of drgnx. An app gives it names as data, and
the editor is one such app.

## What it does

- **Regions.** Each window has a left side, a center, a right (the side panel) and a bottom (rule W9: nothing
  else exists).
- **Center.** A tree of groups. A group holds tabs. A tab shows a `Ref` (a file, a buffer, a page, a session or an
  output). Splits, drag and drop, preview tabs, full size and a temporary layout are intents.
- **Side panel.** Its tabs are declared with `Decl::Panel` (name, icon, `inspector`, `urgent`). The first one is the
  window's first tab. The `inspector` panel shows the window's selection or its pin. A `Target` names a panel and what it
  shows (`key`).
- **Focus, selection, overlays.** One focus and one selection per window, and overlays that return the focus.
- **Presets and layouts.** `Decl::Preset` arranges the regions. `keep_layout` gives the layout of a window as data, and
  `put_layout` makes a window so. A tab that comes back has its id again.
- **Origin rule.** Every intent says who asked (`Origin::User` or `Origin::Program`); a program may only mark.

## The left side's views

A `Decl::Place` is one view of the left side. An app can show them in any way; the editor's title of the left panel
opens them as a list, and there is no icon bar. `title` is the row's words and `command` the command that shows the
place. `navigate` shows a place and gives it the keys. The same place again, without a home page, gives the keys back
to the center and the side stays; a side that lies over the center closes. Nothing in `navigate` hides the side.

## How an app uses it

`smidja` holds no state. The app has one store and one writer. An intent runs on a working copy:

1. `WorkbenchRead::read` gives a `Draft`, the data of the store.
2. `transact(&store, |d| d.open(...))` runs the intent on a copy and returns its answer and the `Change`s it made. A
   refused intent changes nothing.
3. The app writes the changes to its store in one transaction.

The editor's store is the `tafl` models in `app/src/models/workbench.rs`; another app may use any store.

## Declare, do not name

The crate names no feature of an editor. The app declares what it has:

```rust
let mut d = Draft::new();
d.declare(Decl::Place { place: "alpha".into(), icon: "alpha".into(), title: "Alpha",
                        command: "alpha.focus", view: None,
                        sections: vec![], home: None, foot: false,
                        keeps: Keeps::State(KeptKind("alpha")) });
d.declare(Decl::Panel(PanelDecl { name: "props".into(), icon: "props".into(),
                                  inspector: true, urgent: false,
                                  keeps: Keeps::Nothing("It shows the selection.") }));
let w = d.window_new("m0", WinSize::Px { w: 1600, h: 900 }, 1.0, false);
```

A declaration of a view says what the view keeps for the next start (`keeps`), or why it keeps nothing. There is no default:
a view that does not say it does not compile. `smidja` only carries the word; the editor's rule is in
[restore.md](../develop/restore.md).

A page is one tab for each window, and an open with another `key` changes that tab. A kind that is declared `keyed` has a
tab for each key: its key is a part of what the page is, for an open, for a layout that comes back and for rule W3
(`KindTable::same`).

The test `a_plain_app_docks_two_panels_with_no_editor_names` is this example. The test `smidja_has_no_editor_names`
scans the crate's code for the editor's words. `smidja_has_no_editor_dependency` scans its manifest.
