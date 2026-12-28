# Attention

**The rule.** What wants the user's attention is a notice in `tidindi`'s one list, never a bespoke popup or a line of
stderr. The same key updates a notice in place instead of adding one. The list is shown as rows.

**Doing it right.**

```rust
let id = notices.post(tidindi::Notice {
    level: tidindi::Level::Warning, title: "Low disk".into(), body: "2 GB left".into(),
    actions: vec![], key: Some(tidindi::DedupTag("disk".into())),
});                                   // posting "disk" again updates this notice
let rows: Vec<rodd::Row> = notices.rows();   // newest first; a Sjá list
```

- A deduplicated notice keeps its id and counts its postings (`(×3)` in its row).
- A notice with `clear` adds no row: it takes away the notice of its key, when there is one.
- The row's text is `level: title: body`, which is what search, copy and the accessibility tree see; the level's mark
  uses the standard faces (`shadow`, `warning`, `error`).
- A notice may come from any thread. The list that a window shows is made with `Notices::waking`: each change wakes the UI
  thread, which draws when the list's version moved. Who posts a notice wakes nothing by hand, and nothing polls the list.

**One name, one thing.** Only `tidindi::Notice` is called a `Notice`, and only it reaches the user. Other types that
look alike are other things, with their own names:
- `norn::write::notices::InboxRow`: a row of an agent's inbox (the `message` table: "task X changed"). It is read by
  agents through their tools, never shown in the user's list.
- `leidangr::runners::checks::Notice` (to be renamed `WaitLine`): a job that has waited long enough to be told (`jobs why`); the hub turns one
  into a `tidindi::Notice` (with a `key` per job) when it tells the user.
- `kall`'s attention list is the editor's own rows of `tidindi`'s list, not a second model.

**Enforced by:** the conformance test. Owner: `tidindi`. Conformance: `crates/std/tidindi/tests/conformance.rs`.

**Why.** Every ad-hoc notification is one more place that cannot be searched, silenced or read by a screen reader.
