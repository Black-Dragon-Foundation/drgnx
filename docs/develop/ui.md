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
