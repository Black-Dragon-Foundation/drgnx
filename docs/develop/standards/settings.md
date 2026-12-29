# Settings

**The rule.** A setting is defined once in `skipan`, with a kind, a default and a doc, and is read from there. Its
value comes from the stack of levels, most specific last:

```
built-in < setup < user < machine < project < project-local < override < stream < language < document < pane
```

Any setting answers "why do I have this value?": the level, and the file and line when it comes from a file.

**Doing it right.**

```rust
settings.define("editor.tab-width", skipan::Kind::Int, json!(8))?;
settings.attach(skipan::Level::User, user_file)?;        // also machine
settings.attach_project(skipan::Level::Project, project_id, root, root.join(".drgnx/settings.toml"))?;
settings.restrict(skipan::Level::Project, vec![skipan::Rule::Deny("runners.job-keys".into())])?;
settings.reload()?;                                      // the files are read as TOML, with a line per value
let snap = settings.snapshot();                          // a command reads ONE snapshot
let scope = skipan::Scope { project: Some(project_id.into()), ..Default::default() };
let w: i64 = snap.get_in("editor.tab-width", &scope)?;
let why = snap.provenance_in("editor.tab-width", &scope)?;   // level, and file:line for a file
settings.set("editor.tab-width", json!(4), skipan::Level::User)?;   // the file is edited and replaced atomically
settings.set_scoped("editor.tab-width", json!(2), skipan::Level::ProjectLocal, project_id)?;
settings.set_override("editor.tab-width", json!(6), Some(project_id), "user")?;   // in memory
settings.set_scoped("editor.tab-width", json!(2), skipan::Level::Language, "rust")?;
```

## The levels

| Level | Where it lives | Scoped by | Written by |
|---|---|---|---|
| `built-in` | the definition's default | nothing | nobody |
| `setup` | a setup's `settings.toml` (empty until the setups hub lands; `attach` and `set` refuse it) | nothing | the setups hub |
| `user` | `<config>/settings.toml` | nothing | `set` |
| `machine` | `<config>/machine.toml` | nothing | `set` |
| `project` | `<root>/.drgnx/settings.toml`, in the repository | project id | `set`, or a hand edit |
| `project-local` | `<config>/projects/<id>/settings.toml`, outside the repository | project id | `set` |
| `override` | memory (the editor's session) | project id, or every project (`GLOBAL`, `*`) | `set_override` |
| `stream`, `language`, `document`, `pane` | memory | their id | `set_scoped`, extensions |

- `clear_scoped(key, level, scope_id)` removes what `set_scoped` put at a stream, language, document or pane level, and
  watchers hear of the key. An owner that reloads its data (a stream's settings from a newer version) calls it for a key
  the new version no longer lists. A value an extension set stays, and nothing changes (and nothing is announced) for a
  key that is not set there.
- `scoped_keys(level, scope_id)` lists, sorted, the keys `set_scoped` put at a stream, language, document or pane level
  for one id (not an extension's). Together with `clear_scoped` it lets an owner drop the keys a newer version of its
  data no longer lists: `skjal::load_stream_level` does it for a stream's settings.
- `project-local` wins over `project`: it is where a user's private "not for this project" choices go, so they never
  land in a commit.
- The project, project-local and override levels are scoped by project id (`Scope::project`), so one hub serves many
  projects at once. A read with no project sees levels 1 to 4 and the global override.
- A project override beats the global one. `set_by_extension` takes the stream, language, document and pane levels only.
- The WIT names of the levels are the names above (`Level::name`).

## Files

- A settings file is TOML. Keys are dotted paths: `editor.tab-width = 4`, or `[editor]` and `tab-width = 4`.
  A table that holds no defined key is walked; a key that is not defined is a problem, and the rest of the file stands.
- The limits are 1 MiB per file and a nesting of 32 tables.
- **Provenance.** Each value has the file and the line of its key, `Source::File { path, line }`. A `setup` value has
  `Source::Setup { name, commit, path, line }` and an override has `Source::Override { source }`, shown as
  `override (editor: <source>)`.
- **Writing.** `set` edits the file as a document (`toml_edit`): comments, the order and the other keys stay, and a
  replaced value keeps the comment after it. The new text replaces the file through `eitri`. A file that does not parse
  is refused and left as it is, and a failed write changes nothing in memory.
- A bad entry is reported with its file and line, and the rest of the file stands. A file that does not parse (or is
  over the limits) keeps its level as it was.
- **Kinds.** `Bool`, `Int`, `Float`, `Str`, `List` (of strings) and `Value`: any TOML value (a table, a list of
  tables), read into JSON. A definition may carry a **decoder** (`Options::decoder`) that checks every value read from
  a file or set; its refusal is a problem with file and line, and that one entry falls back.
- **Merge.** A setting is `Merge::Replace` (the default: the most specific level's value replaces the whole value,
  lists and tables included) or `Merge::Union` (a list: the levels' items are joined from the least specific up
  without repeats). A level drops an item of a lower one with a list beside the key, named `KEY-remove`:

  ```toml
  search.ignore = ["node_modules"]
  search.ignore-remove = ["target"]
  ```

  The provenance of a union is the most specific level that took part. The third way, `Merge::Narrow`, is for a setting
  that a repository can only make stricter ([A repository's file](#a-repositorys-file)).
- **On error.** `OnError::Strict` (the default: a refused entry is skipped and the level below shows) or
  `OnError::LastGood` (the entry that was good before the file changed stays). The mode is `snapshot.on_error(key)`.

## Restrictions

A repository is not the user. `Settings::restrict(level, rules)` replaces the rules of a file level (or `setup`):

- `Rule::Deny(key)`: the key may not be set at the level. On load it is skipped with one problem per file read
  (`.drgnx/settings.toml:7: runners.job-keys may not be set at the project level; skipped`), so the user's value shows
  with the user's provenance. `set` at that level is refused (`villa::Kind::Refused`).
- `Rule::InsideProject(key)`: the key holds a path or a list of paths that must stay inside the project root once
  `..` and links are followed (a part that does not exist yet is resolved by name). A path that leaves it is skipped on
  load, and `set` refuses it. The root is the one given to `attach_project`; a level with no known root skips the key.
- A restriction is a property of the level, not a second schema: `project-local` carries none, since it is the user's
  own file.

### A repository's file

Some settings say what the search may show. A repository can make it show less than the user wants, and never more.
`Merge::Narrow(join)` at the key's definition says so: `join` gets the value of the repository's file (`project`) and the
value below it (the user's), and gives the value for the project. Each other level replaces the whole value, as with
`Merge::Replace`. `settings get` names each file of a joined value.

| Key | The join (`hattr::narrow`) |
|---|---|
| `search.off` | off when the repository or the user says off |
| `search.rules` | the repository's lines, then the user's: the last line that matches counts, so the user's line wins. `include` is the user's list when the user has one, else the repository's |

- **A link can move a path.** `Rule::InsideProject` looks at the path when the file is read. A link can take the path out
  of the project later, so a reader of `search.base` checks it again at each use, with the same function
  (`skipan::inside`), for a relative path and an absolute one. A base from the user's own file is not bound to the project.
- **A file that cannot be read.** When the project's file, or its entry of one of these three keys, does not read, the
  search of that project is an error that names the file, the key and the type (`snap.unread_in`). A fallback could show
  what the user keeps out. Other projects, and other keys, go on.
- **A change counts at once.** A project of the search opens again when one of its three values moves. The open first takes
  out the rows and the vectors of what is out now, and answers nothing before that.

## Snapshots

A snapshot never changes: a reload or a `set` while a command runs does not alter what it sees. `Settings::watch`
announces the keys that changed (for the global stack and for every project). Stream, language, document and pane
values belong to one stream, language, document or pane: `snap.get_in(key, &Scope { language: Some("rust".into()), .. })`
reads for that scope.

A file that does not parse and an entry that is refused leave another value in effect (the last good one, or the level
below). `snap.unread_in(key, &scope)` says so: the level whose file can say another value of the key, and the problem.
It is none when a more specific level holds the value. A reader whose act cannot be taken back asks it and stops. The
values and the problems are of one snapshot.

**Extensions** set values through `Settings::set_by_extension(extension, key, value, level, scope_id)`, which takes
the stream, language, document and pane levels only: every other level is refused. The value is kept in memory, never
written to a file, and its provenance names the extension.

The hub's side is `hattr` (`docs/develop/settings.md`, "How the hub reads its settings"): it attaches the project and
project-local levels per served root, restricts the repository's project file by `hattr::trust::CLASSES`, and holds an
override of a trust key until the user confirms it.

**Enforced by:** the layer rows (a UI crate may not depend on `toml_edit`: files are read and edited through skipan), and the
conformance test. Owner: `skipan`. Conformance: `crates/std/skipan/tests/conformance.rs`.

**Why.** Settings read from a second place have no provenance and no reload; a value read twice in one command can
change between the reads; a repository that can set a trust key can run code on the user's machine.
