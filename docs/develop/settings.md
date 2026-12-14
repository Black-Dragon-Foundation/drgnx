# Settings (contributors)

How drgnx's settings work inside: the files, the layers and how they are applied, and the reader for the data subset
of Emacs Lisp that `huginn` keeps. The user's side is [docs/guide/settings.md](../guide/settings.md).

> The runtime's settings standard (`skipan`: TOML files, the levels from built-in to pane, restrictions) is
> [standards/settings.md](standards/settings.md). The hub reads its settings through `skipan` (the next section).

## How the hub reads its settings (`hattr` over `skipan`)

- **Files.** `<config>/settings.toml` (user), `<config>/machine.toml` (machine), the project's
  `<worktree>/.drgnx/settings.toml` (project, the worktree served last) and
  `<config>/projects/<id>/settings.toml` (project-local, never committed; `<id>` is the first 16 hex digits of the
  sha256 of the main checkout's canonical path, `hattr::project::project_id`). The shipped defaults are
  `settings/defaults.toml` (embedded as `DEFAULTS`).
- **Names.** A key is `<area>.<rest>` (`search.battery-gpu`, `runners.jobs-overlay`, `recordings.root`); the runtime
  settings are the `RUNTIME` list in `hattr`. Provider and profile fields stay snake_case.
- **The store.** `hattr::Settings` holds the stack, serves a root (`serve`, which attaches the two project levels),
  keeps the last good values in `runtime.db` (kv) and answers `RuntimeValues`. A file that does not parse or a value of
  the wrong kind is a `Problem` (one notice, the last good value stays).
- **Overrides.** `config/settings` sets the override level and persists it in `decisions.db` (a source store that an update never makes again; `kv` of `runtime.db` held it before).
  `Settings::set_overrides` is the trusted internal path.
- **Trust.** `hattr::trust::CLASSES` lists the keys a repository's project file may not set (Deny) and the ones that
  must stay inside the project (`search.base`); each skipped key gives one notice. norn's agent deny-list
  (`deny::NAMES`) mirrors the Deny keys, and a test checks it. A `config/settings` override of a trust key is not
  applied at once: it is held (`Settings::ask_overrides`), the call answers `pending`, and the user's UI answers with
  `config/settings-confirm` (`allow` true or false; user class only, so an agent connection gets `not-allowed`).
  Nothing pending is stored in kv. A pending entry expires after `PENDING_WAIT` (120 s) with a notice; expiry is
  checked lazily, at the next `config/settings`, `config/changed` or confirm.
- **Old files.** `hattr::migrate::convert_el` turns an old `settings.el` into TOML (keys renamed, alists as tables,
  comments kept; `:caps ()` is left out rather than written as `[]`). Nothing else reads `huginn` data in the hub.
- **An edit applies at once.** `settings::watch` (started by `server::run` once the files are open) looks at the files'
  stamps every second of real time (`Settings::files_changed`: the user, machine, served project and project-local
  files) and reads them again (`Front::refresh_settings`) when one changed. A file that does not parse keeps the last
  good values and gives its notice, as at start. It is a timer on `eykt::clock::real_interval`, not a file watcher, so
  no served folder needs adding or removing as sessions come and go. Conformance:
  `settings/a-file-edit-applies-without-a-restart`.
- **The disk keys.** `hattr::disk` defines every `disk.*` key (one decoder each, a role each: `Parent`, `Lowering`,
  `Share`) and `hattr::disk::apply` sets one field of a `forseti::disk::policy::RawPolicy`. Its `rules()` deny every key
  that is not `Lowering` at the `project` level (one notice per skipped key), and `norn::options::deny` has the prefix
  `disk.`, so an agent's `work op=setting_change` never sets one. The resolver is `leidangr::runners::disk_policy::policy_for`:
  each parent key at its own level, then the `disk.machine` table of the runner's name, then each project's child values
  (only a value whose level is `project` or `project-local`), clamped inside the parent's. The policy keeps its notices.

## The editor's settings (`app/src/settings.rs`)

The editor's keys (`ui.zoom`, `ui.theme`, `font.<role>.family|size|weight|italic|line-height`) are `[[setting]]` tables in
`settings/defaults.toml`: a name, a kind (`bool`, `int`, `float`, `str`, `list`), a default, an optional `min` and `max`
for a number, and a doc. `skipan::define_shipped` reads them, so the hub and the editor define the same keys from the same
data. The font rows must equal `stafr::FontSettings::default()` (a test holds them).

- **The hub is the one writer.** `settings/set` takes these keys at the user, machine, project and project-local levels,
  as it takes a runtime setting, and checks the value by the definition (the range included). The hub itself reads none of
  them.
- **A change is announced.** `hattr::Settings::recompute` compares the editor's values as well as the runtime ones, so a
  `settings/set` of an editor key, or a hand edit of the file, is one change of the bus store `settings`.
- **The editor reads, never writes.** It attaches the user and machine files (`skipan::USER_FILE`,
  `skipan::MACHINE_FILE`) read-only, skips the keys that are the hub's, and reads the files again when the bus announces
  a change (`erindi::Hub::follow(["settings"])`, on the work pool, not the UI thread). A user command (a zoom step)
  calls `settings/set`; its result shows when the bus says so.
- **No hub.** The change is applied at once as the editor's own override level (memory), with one notice (`tidindi`) that
  it is not saved. The override stays for the session.
- **Project levels.** The editor does not read a project's `.drgnx/settings.toml` or its project-local file yet: the
  project id is minted by the hub, and no wire method names it for a root.

## The stream level

A stream (see [streams.md](streams.md)) has its own settings, the most specific level. `spor` keeps them in its store
(`stream_setting`), written only by `streams/setting-set` through the one `transition`; a fork copies the parent's
settings. The hub does not load them into `skipan`: `spor` reads its own rows, for example `coarse_above` (the log size
above which a take is coarse), and falls back to the project value when a stream has none. A user may set any stream key;
an agent may not (the conformance scenario `streams/settings-set-user-only`).

## The data subset

Settings files in the Lisp syntax are data, never code: nothing `load`s them. `crates/core/huginn` reads them and is
tested against the cases in `test/fixtures/huginn/cases.json`, which were written to agree with Emacs's `read`.

What the subset holds, and what the reader refuses:

| Syntax | Status |
|---|---|
| comments `;` | accepted (kept as gaps for spans) |
| integers: decimal, trailing dot, `#x`, `#o`, `#b`, `#NrN` | accepted. Values beyond i64 are refused with a problem (no setting needs a bignum) |
| floats, incl. `1.0e+INF`, `0.0e+NaN` | accepted |
| strings: every escape incl. `\uNNNN`, `\U00NNNNNN`, `\N{U+X}`, `"\ "` (dropped), backslash-newline (dropped); `\xNN` and octal escapes below 0x80 | accepted |
| strings Emacs reads as **unibyte** with a byte ≥ 0x80 (`"\xe9"`, `"\351"`, `"\M-a"`), and multibyte strings with a raw byte (`"é\xe9"`, which Emacs reads as the raw-byte character 4194281) | refused. The writer never emits them |
| `\N{NAME}` | refused: it would need the Unicode name table, and the writer never emits it. A listed divergence from Emacs |
| chars `?a`, `?\n`, `?\C-a`, `?\^a`, `?\M-x`, `?\s`, `?\^?`, and the modifiers `?\s-a`, `?\H-a`, `?\A-a`, `?\S-a` | accepted, as the integers Emacs gives (`?\C-a` → 1, `?\M-x` → 134217848, `?\s-a` → 8388705) |
| symbols with escapes (`foo\ bar`, `\,x`, `1+`, `-`, `:kw`), `nil`, `t` | accepted |
| lists, dotted pairs, vectors | accepted |
| `'X` and `#'F` | accepted as `(quote X)` and `(function F)`; one top-level `quote` or `function` on a value is dropped (by the settings-file reader, not by `read`) |
| `` ` ``, `,`, `,@`, `#s(`, `#(`, `#[`, `#&`, `#N=`, `#N#`, `#@`, `#$`, `#.`, `##`, `#_`, `#:` | refused with a span. `#.` is invalid in Emacs anyway |
| a file that is not valid UTF-8 | refused. Emacs would decode it to raw bytes. A listed divergence from plain `read` |
| depth > 64, file > 1 MiB | refused |

How `huginn` reads it (`crates/core/huginn/src/read.rs`), where Emacs's `lread.c` has rules the table does not
spell out. Each is pinned by a row in the shared table or a test in `read::tests`:

- **Values are Emacs's.** Escapes, modifier chains (`?\M-\C-a`, `"\M-\M-a"`), `\x` with three or more digits (a
  character, not a byte: `"\x080"` is U+0080), octal above `\177`, `?\C-%` (the control bit), `"\C- "` (NUL), and
  `\N{U+41.}` (Emacs allows the trailing dot) all give what Emacs gives. Reading never recurses, so a long modifier
  chain or a deep file cannot exhaust the stack.
- **Tokens end where Emacs ends them.** Whitespace is every control character, space and no-break space. A symbol
  ends at whitespace or `"';#()[]`,` (not at `?` or `.`: `a?b` is one symbol). A token is a number only when the
  whole token has number syntax (`1+`, `1.5.`, `0x10`, `.e5` are symbols; `1.` is the integer 1). A radix integer
  needs no delimiter after it (`#x10.5` is 16 then 0.5). A character literal must be followed by a delimiter (`?ab`
  is refused), except `? ` and `?\t`.
- **Dots.** A `.` is the dot of a dotted pair only when whitespace, `"';([#?`,` or the end follows; otherwise it
  starts a symbol (`(a .)` is `(a \.)`). A dotted tail that is a list joins it: `(a . (b c))` is `(a b c)`,
  `(a . nil)` is `(a)`, `(a . 'b)` is `(a quote b)`.
- **`#` forms.** Only `#'`, `#x`, `#o`, `#b` and `#NrN` are data. `#!` is refused too, though Emacs skips the
  rest of its line: a settings file has no use for a script line. Every other `#` form is refused as a reader macro,
  including the char-table `#^[`, which the row above does not name, and `#t`.
- **Depth** counts lists, vectors and `'`/`#'` (each is a list in the datum): 64 levels read, 65 are refused.
- **Spans** are byte offsets: a list's span runs from its `(` to its `)`, a string's includes its quotes, and every
  span re-read alone gives the same datum. The `quote` or `function` that a `'` or `#'` stands for has that token
  as its span.

Found while building `huginn`, beyond the listed divergences: a string with a character that UTF-8 cannot hold, a
surrogate or a code point beyond U+10FFFF (`"\uD800"`, `"\x110000"`), is read by Emacs and refused by `huginn`
(`NotUtf8`). The writer never emits either.

## Reading a settings file in Rust

`huginn::form::parse_settings(bytes, expect_head, limits)` reads one settings file (`crates/core/huginn/src/form.rs`).
The file is one form, `(HEAD :version 1 META… ENTRY… SECTION…)`, whose head must be `expect_head`
(`drgnx-settings` or `drgnx-workspace-settings`).

- **Refused whole** (`Err(Refusal)`, kind `Syntax`, or the reader's own): no form or more than one, a wrong head, no
  `:version`, a `:version` other than 1 (a higher one says "written by a newer drgnx").
- **Meta** is the leading `:key value` pairs: `:version`, `:roots`, `:project`, kept in `meta` with their colon. An
  unknown or repeated meta key is a problem.
- **Entries** are `(VAR VALUE)` or `(VAR VALUE :merge KIND)`; one leading `quote` or `function` on the value is
  dropped (`''a` leaves `(quote a)`). `(:mode MODE ENTRY…)` is allowed anywhere; `(:dir "D/" ENTRY…)` and
  `(:eval FORM…)` only under the head `drgnx-workspace-settings`, and a `:mode` may sit inside a `:dir`, nothing else
  nests. An `:eval` becomes an entry with `var` `":eval"` and the list of its forms as value.
- **Problems** are per entry and the rest of the file stands: a malformed entry, a section where it is not allowed, or
  a second entry for the same variable in the same scope path (the problem names both lines; the first stands).

`huginn::de` (feature `serde`, off by default) is a `serde::Deserializer` over a `Node` (`de::from_node`,
`de::Deserializer::new`):

| Lisp | Rust |
|---|---|
| plist `(:on-error strict :max-turns 3)` | struct: key without its colon, `-` as `_` (`on_error`, `max_turns`) |
| alist `(("a" . 1) (b 1 2))` | map: `(K . V)` gives `V`; `(K A B)` is `(K . (A B))`, so `V` is the list `(A B)` |
| list or vector | sequence |
| dotted `(A . B)` (or a two-element list) | 2-tuple |
| `nil` | the empty value the type asks for: empty sequence or map, `None`, `false`, a unit |
| `t` / `nil` | `bool` |
| string or symbol | string; integers `i64`; floats `f64` (an integer also fits a float) |
| symbol or string, or `(VARIANT …)` | enum: unit variant, or the rest of the list is the variant's value |

An `Error` carries the byte span of the node that did not fit. Use `serde_path_to_error::deserialize` around
`Deserializer::new` for the path; `huginn` itself does not depend on it.
