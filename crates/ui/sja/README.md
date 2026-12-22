# sja

Sjá ("sight") holds the model of a hub-fed view as the hub computes it, and the wire patch that carries it. The hub
stays the only source of data and of navigation rules. Sjá names no view, no kind and no field: every word in a model is
the hub's.

What a view's instance keeps (its selection, its focus, its rows and how they are drawn) belongs to the UI's documents
(`mynd`, `docs/develop/ui.md`). `tafl::wire` turns a windowed list of the model into the splices of a `tafl` collection
(`docs/develop/engine.md`).

## Crate rules

- Standard library, plus `serde_json` (no default features but `std`): the wire is JSON, which the hub writes.
- No threads, no I/O, no clock of its own.

## The model

A view's model is a **descriptor**, **nodes**, **edges** and **lists**:

```text
Descriptor = {scheme: "links" | "list" | "tree", chain_kinds, match_fields, lists, classes, flags,
              forms: [{name, list?}], start?}
Node       = {id, kind, parent?, flags: u32, nav: {link: id}, navs: {form: {link: id}},
              fields: [[name, string | int]], rows: [row key], then?}
Edge       = [from, to, kind]
List       = {name, ids, total?, from?}          ; windowed when total is set
```

A patch is `{"ops": [...]}` with ops `reset`, `nodes` (insert or replace), `remove`, `edges {add, remove}`, `list` and
`splice {name, at, remove, ids, from?}` (`src/wire.rs` decodes it; a malformed patch is an error and changes nothing).

**Caps** per view: 200,000 nodes, 400,000 edges, 64 lists, 20,000 entries in an unwindowed list, field values cut at
4 KiB, 65,536 vocabulary words.

## History

Until the Living Document UI's Task 7 (2026-12-08), Sjá also held each instance's state (selection, form, search, lit
and ticked sets, classes), the rows of the host views with their draw, a model queue, the C ABI the host glue called
(`sja_call`, `include/sja.h`), its guard, the typed decode, the minimap's layers and the status bar's fit. The editor that
called it is retired, and they went with it; the bar's fit is `mynd::layout::bar`, and the resync breaker is `tafl::wire`'s.
