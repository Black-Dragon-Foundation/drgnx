# The drgnx core

> **Retired (the Emacs framework).** This page describes the Emacs core (`core/*.el`, the module system, the Lisp
> registry), which is no longer in the repository. Its claims about modules ("every module can be turned off", what a
> teardown undoes) are about that code and are not kept true. The Rust editor's commands are in the registry (`bod`),
> its settings in `skipan`, its extensions in `sattr`; see [architecture.md](architecture.md). The page stays only until
> its remaining parts are moved or deleted.

The core is what every drgnx session loads before any module: paths, staged hooks, the no-prompt guard, the
command registry and every surface generated from it, the command palette, and a minimal module system. It uses
no third-party packages. Boot it with `emacs --init-directory <checkout>/init` — or in a harness session with
`bin/drgnx ui start --config drgnx`.

```
init/early-init.el   packages not activated by Emacs (drgnx-init activates drgnx's own — packages.md); no tool bar
init/init.el         core/ on the load path, (require 'drgnx), (drgnx-init); a plain GUI start (not a daemon,
                     not drgnx safe) serves `drgnx PATH' under the name drgnx unless another drgnx does
core/drgnx.el        drgnx-init: guard on, staged hooks armed, keep-running choice read, the first window's Welcome
                     (a first start only), packages activated, core commands, modules, surfaces (DRGNX_SAFE — drgnx
                     safe — skips packages and modules)
core/drgnx-ui-kit.el  the UI kit: glyphs by meaning, status faces, buttons, the close button (the UI kit section)
core/drgnx-session.el  drgnx PATH's Emacs side, Open Folder…, keep running or quit, Quit drgnx; session.eld is a config file (../guide/opening.md)
core/drgnx-macos.el  the drgnx app on macOS (drgnx macos-app; ../guide/opening.md)
core/drgnx-tty.el    terminals, batch-safe: which one, what it can do, keys it can send, terminfo, tmux (../guide/terminal.md)
core/drgnx-tty-recommend.el  a terminal that sends every key: installed ones, the install command per OS, the opt-in opener
core/drgnx-tty-fallback.el   keys a legacy terminal cannot send: their Alt+Shift and F6 forms, drgnx-tty-sendable-key (the layer: modules/ui/drgnx-tty-fallback-layer.el)
core/drgnx-file.el   files drgnx keeps: the bounded reader, the atomic writer, the locked update, backups (below)
core/drgnx-shell-env.el  PATH, MANPATH, INFOPATH from the login shell, once per start, asynchronously; never a key;
                     the hub follows (env/set); Shell: Reload Environment (../guide/shell.md)
core/drgnx-owner.el  who owns a Lisp file: a package (its directory), emacs (lisp-directory), drgnx (the module)
core/drgnx-heap.el   Help → Heap Audit: the live heap by owner, shared data counted once; snapshots; the budget
                     table and drgnx-heap-check (autoloaded; ../guide/speed.md)
modules/<category>/drgnx-<name>.el   one drgnx-module-define per file
```

## Paths (`drgnx-paths.el`)

`drgnx-dir` is the checkout (code only, never written to). Every other folder comes from one rule,
`(drgnx-paths-dir KIND)` for KIND `config`, `state`, `cache` or `data` (a directory name ending in `/`; the table is in
[files.md](../guide/files.md#where-drgnx-keeps-its-files)). `bin/drgnx-paths.sh`'s `drgnx_dir KIND` is the same rule in
bash: `bin/drgnx` sources it, and `install.sh` carries a byte-identical copy between its `# >>> drgnx-paths.sh` and
`# <<< drgnx-paths.sh` lines (curl pipes it, so it cannot source a file); `drgnx-paths/matrix-elisp-and-bash-agree`
and `drgnx-bin/install-carries-drgnx-paths` keep the three equal (the matrix runs bash a second time with
`BASH_COMPAT=32`, macOS's bash 3.2 rules). Only a value that begins with `/` counts
(`drgnx-paths-env-dir`): unset, empty, relative and `~/…` mean the default. Nothing is memoized (env/set changes the
variables). Compatibility: with `$DRGNX_CONFIG_DIR` unset, no `$XDG_CONFIG_HOME/drgnx` and an existing
`~/.config/drgnx`, the config dir stays `~/.config/drgnx/`; `(drgnx-paths-config-moved-p)` then returns where it
belongs, and the doctor's `config-dir` check warns. `(drgnx-user-dir)`, `(drgnx-state-dir)`, `(drgnx-cache-dir)` and
`(drgnx-data-dir)` are one-line wrappers. The data dir holds `elpa/`
(the packages every session uses), `generations/` and this machine's files that must not travel (`emacs`,
`systemd/`, `applications/`: [second-machine.md](../guide/second-machine.md)); `(drgnx-package-cache-dir)` keeps downloaded package files
([packages.md](../guide/packages.md)).
Every helper expands with `default-directory` bound to `"/"`, so a `~` is always the local home: in a remote
buffer (a Tramp `*scratch*`, dired over ssh) a timer, hook or save never makes Tramp contact the host;
`drgnx-paths-dir` also binds `file-name-handler-alist` to nil, so even a variable that looks remote is a local name, as in bash.
Started with `--init-directory <checkout>/init`, Emacs keeps its own state (`user-emacs-directory`: auto-save list,
histories) in `(drgnx-state-dir)emacs/` and native code in `(drgnx-cache-dir)eln-cache/` (`init/early-init.el`), so
nothing is written into the checkout; a harness session keeps both in its run directory. `custom-file` is
`(drgnx-user-dir)custom.el` (set and made when missing by early-init, loaded by `drgnx-init` once the packages are activated and guarded, as
config.el is: an error is said, `drgnx safe` skips it): Customize and `package-install` save there,
never into the checkout's tracked `init/init.el`.

## Files drgnx keeps: drgnx-file (`drgnx-file.el`)

One reader and one writer for every file drgnx keeps. It requires only `cl-lib` and `subr-x`, so an
`emacs --batch -Q` hub loads it. Every name is used with no file name handlers and `default-directory` `"/"`:
nothing here reaches Tramp, and nothing prompts or visits a buffer. Errors: `drgnx-file-refused` (data
`(FILE REASON)`) and `drgnx-file-busy` (data `(FILE HOLDER)`), both `file-error`s.

**Which call.** Config files go through drgnx-config, which uses this layer. State files change through
`drgnx-file-update` with `:on-unreadable 'backup`. Reports and other files rewritten whole use `drgnx-file-write`
with `:fsync nil`. Text files drgnx writes (unit files, desktop entries, exports) use `drgnx-file-write-text`.
A state file whose content grants something falls back to granting nothing: trusted-folders.eld
(`core/drgnx-trust.el`) trusts no folder when it is unreadable, has a mistake or has a newer `:version`, and its
writer (`drgnx-trust--write`) backs up the first two and refuses the third (`user-error`), since `:on-unreadable
'backup` covers only a file that does not read. Its reader also drops remote entries and those Trust This Folder
refuses (`drgnx-trust--read-entry-p`: `file-remote-p` only parses, and the truenames are taken with no file name
handlers, so a read at startup or from the palette never connects; an entry that signals is dropped), and messages
once per change of an unusable file. The mode body reads under `condition-case`, so a bad file never keeps a guard
off. Untrust This Folder takes effect in the session (`drgnx-trust--added`) even when the file cannot be changed.

The display-buffer entry is checked by `drgnx-rules--sync-entry-notice` (a startup hook), which posts the
`(wb . display-buffer-entry)` warn condition, cleared when the entry is back; there is no `wb-report.eld`, no
`modules-report.eld` (`drgnx-modules-report` stays in memory) and no `:problems` in `keys-report.eld` or
`:fallback-problems` in `terminal-report.eld`: the doctor's `modules`, `display-rules` and `key-problems` checks are
`drgnx-doctor-define-notices` declarations, and the Terminal keys row appends the `terminal` notices. The report files
in the state folder go this way: `agent-checks.eld` (`drgnx-agent-check-remember`, `:private t`) and `check/durations.eld`
(`drgnx-check--save-durations`) and `terminal-report.eld` (`drgnx-tty-frames--save-report`, from a terminal frame's
hooks: an error goes to `drgnx-hooks-problems`) are written with `drgnx-file-write ... :fsync nil`, so a failed write
keeps the old report. A terminal report waits for tmux on the way, and Emacs runs other work then: it reads the file
again just before it writes, and writes nothing when a newer report of the same terminal was written meanwhile
(`drgnx-tty-frames--report-pending`), so older caps never replace newer ones. They are read with `drgnx-file-read`: `drgnx-tty--read-report` (which ui/terminal's
`drgnx-tty-frames--read-report-data` calls too), `drgnx-agent-check-results`,
`drgnx-check-durations` and the doctor's `drgnx-doctor--state-file` / `drgnx-doctor--keys-report` give the data of an
`ok` file, else nil (missing, over 1 MiB, a mistake, text after the form, not plain data). A report is rebuilt by its
next run, so a report with a mistake is not kept aside.

**drgnx-exec.el.** The editor's client for the hub's jobs (`exec/*`; `docs/guide/jobs.md`, "The editor's jobs").
`drgnx-exec-get` and `drgnx-exec-list` read `drgnx-exec--jobs`, a cache that
`drgnx-exec-sync` fills from `exec/list` and the `exec-done` events (bounded by `drgnx-exec--keep`; a closed hub
connection marks it stale, and the next event refreshes it): they never call the hub, so a timer or redisplay may use
them. The editor calls `drgnx-exec-sync` each time its subscription to the hub is answered (`drgnx-hub-core--subscribed`, [the hub client's core](hub.md#the-clients-core))
and `drgnx-exec-unsync` in `drgnx-hub-disconnect`; a batch Emacs that waits on a job (the onboarding CLI) calls it
after its start is answered. `drgnx-exec-start` and `-stop` are asynchronous; `drgnx-exec-log` is a synchronous call for commands (it refuses
under `inhibit-interaction`): one `exec/log` with `tail_bytes`, so the hub reads only the log's end. `drgnx-exec-unsync` removes the hooks and clears the cache.

**Reading.** `(drgnx-file-read-bounded FILE &key max-bytes)` gives the file's text decoded as UTF-8, or nil when it
does not exist. It refuses, in this order:
- a remote name (`/method:host:…`): "a remote file";
- a symbolic link to nothing;
- anything that is not a regular file, checked by the mode string before opening, so a FIFO never blocks
  (`file-attribute-type` is nil for a FIFO as for a file);
- a file over `drgnx-file-max-bytes` (1 MiB), also one that grew past it while it was read. It is never truncated.

A file swapped for a FIFO between the check and the open would still block: Emacs cannot open without blocking.

`(drgnx-file-read FILE &key max-bytes)` gives `(:status S :data D :text T :problem P :stamp ST)`:
- S is `absent` (missing, empty, or only whitespace and comments), `ok` or `unreadable`.
- It reads exactly one form with `read-circle` and `read-symbol-shorthands` nil. These are problems: `#1=`, text
  after the form, lists or vectors nested deeper than `drgnx-file-max-depth` (64), and any object other than a
  symbol, a number, a string without text properties, a cons or a vector (records, `#s(hash-table …)`, byte-code,
  bool-vectors, char-tables).
- Before `read`, the text is held to the data subset both settings readers share (Ratatoskr's `huginn` is the
  other; the table is in [settings.md](settings.md#the-data-subset)), because `read` alone accepts code and syntax
  huginn reads differently. In this order, the first one found is the problem, at its line and column:
  - a raw byte (charset `eight-bit`): what decoding makes of bytes that are not valid UTF-8 ("not valid UTF-8");
  - the token check, `drgnx-file--scan` (`drgnx-file--token-check` gives `(POS . WHY)` for a string): a backquote,
    a comma (`,` and `,@`), and every `#` syntax except `#'`, `#x`, `#o`, `#b` and `#NrDIGITS` (`#s(`, `#(`, `#[`,
    `#&`, `#^[`, `#N=`, `#N#`, `#@`, `#$`, `#.`, `##`, `#_`, `#:`, `#!`). It walks the tokens as lread.c's `read0`
    does and reads each atom with `read` itself, so a string, a comment, a character literal (`?\``, `?,`) or an
    escaped symbol character (`\,x`) never trips it;
  - the atoms it reads (`drgnx-file--atom-why`): a unibyte string with a byte above 127 (`"\xe9"`, `"\351"`,
    `"\M-a"`), a multibyte string holding a raw byte (`"é\xe9"`), and an integer beyond 64 bits.
  `drgnx-file--walk` checks the same atoms in the data read, so a write's read back refuses them too: drgnx never
  writes them. `\N{NAME}` stays accepted here (huginn refuses it: the listed divergence). Both readers' tests read
  one case table, `test/fixtures/huginn/cases.json` (its README has the format); a case goes there, never to one
  side only.
- P is `(:text STRING :line N :column N)`, both 1-based. A refusal of the bounded read is a problem at line 1.
- ST is `(drgnx-file-stamp FILE)`: `(INODE MTIME SIZE)` of the truename from one `file-attributes` call. The inode
  sees a file renamed over another within one mtime tick. The stamp is taken before the read, so a change in between
  shows as a change at the next compare.

**Writing.** `(drgnx-file-write FILE DATA &key header mode private (fsync t) pretty text max-bytes)` returns the path
written:
- Content over MAX-BYTES (default `drgnx-file-max-bytes`, the read limit) is refused ("over N bytes") before any
  temp file is made, so drgnx never writes a file its own reader would refuse. A file that grows passes a larger
  limit, to its reads too.
- It writes to FILE's truename, so a symlink stays a symlink, and makes missing folders. A non-regular file there is
  refused.
- The content goes to a temp file `.NAME.tmp-XXXXXX` beside the target (made 0600), which is renamed over it. A
  reader sees the old file or the new one, never half of one. An error before the rename leaves the old file and
  deletes the temp file.
- The mode is the old file's, else MODE, else 0644. With PRIVATE it is 0600 for a new file, and an old file loses its
  group and other bits.
- The content is HEADER (comment lines), then TEXT when given, else DATA printed by `prin1` (`pp` with PRETTY) with
  `print-length`, `print-level`, `print-circle`, `print-integers-as-characters` and `float-output-format` nil, in
  UTF-8. A user's `print-length` never shortens a file.
- The temp file is read back by `drgnx-file-read`'s rules and must be `equal` to DATA, else the write is refused
  ("not printable as data") and the target is untouched. A buffer object, a hash table or a TEXT that is not DATA
  never reaches the file.
- FSYNC binds `write-region-inhibit-fsync` to nil. No lock file is made, and no buffer visits the target, so one that
  visits it is never modified or asked about.

`(drgnx-file-write-text FILE TEXT &key mode private (fsync t))` writes text with the same rules, no read back and no
size limit: reports, units and exports are not read back through the bounded reader.
The text files drgnx writes all use it: the markdown export (`drgnx-surfaces-export-markdown`: an old file keeps its
modes, a new one gets 0644), the systemd unit (`drgnx-pkg-service-unit`), the Linux desktop entry, the `config.el`
template (made only when the file is missing) and the agents' settings files and their backups (below).

`(drgnx-file-append-line FILE LINE)` appends LINE and a newline to a log drgnx keeps (JSON Lines: the GC census's day
files, [perf.md](perf.md)): one `write-region` append, no read back, backup, lock or fsync; a new file is 0600 and
missing folders 0700. A LINE with a newline, a remote name and anything there that is not a regular file are refused.

**The locked update.** `(drgnx-file-update FILE FN &key on-unreadable (timeout 1.0) max-bytes header pretty render)`
takes the lock, reads the file fresh, and writes `(FN DATA)`. FN gets a deep copy of the data, so a `plist-put` in
place is a change like any other, and nil for an absent file. When FN's result is `equal` to the data, nothing is
written. MAX-BYTES limits both the read and the write. RENDER, when given, is called with the old text, the data as
read (untouched by FN) and the new data, and returns the text to write (a surgical edit that keeps comments). The
lock is released in `unwind-protect`.
- An unreadable file is refused (`drgnx-file-refused` with the problem) and left untouched.
- With `:on-unreadable 'backup` (state files only), it is copied aside first and FN gets nil.
- A write from a timer, filter or sentinel passes `:timeout 0` and skips the write on `drgnx-file-busy`. The site's
  next run writes.

**The lock** is the directory `.NAME.lock/` beside the truename. `make-directory`, without parents, decides who holds
it. Its `owner` file holds `(:pid :host :started :time)`. `(drgnx-file-lock-holder FILE)` reads it.
- An attempt is made every `drgnx-file-lock-retry` (10 ms) while one holder has had the lock less than TIMEOUT. With
  TIMEOUT 0 there is one attempt. Then `drgnx-file-busy` names the holder. It never prompts. TIMEOUT counts per
  holder: a lock that changes hands is in use, not stuck, so two writers at once (two Trust Folder commands, each with
  many changes) both land, the later one waiting its turn behind the other's changes.
- A lock is stale when its `:time` (or, with no owner file, the directory's mtime) is older than
  `drgnx-file-lock-stale` (10 s). It is also stale when it is on this host and its pid is gone or started at
  another time (`:started` compared within 1 s), so a reused pid is not taken for the holder. Where Emacs cannot
  tell a process's start time, only the age counts.
- A stale lock is renamed to `.NAME.lock.stale-PID-RANDOM` and deleted, then `make-directory` decides again. A lock
  is released only while its owner file is still the holder's.
- **Limits.** Two processes stealing one stale lock within milliseconds can both hold it: the second renames the
  first's fresh lock away. Plain files cannot compare-and-swap.
  A holder that keeps the lock over 10 s loses it, so FN must stay a quick change of data. A call to
  `drgnx-file-update` inside FN on the same file waits for itself and ends busy. On a network filesystem the
  rename and `make-directory` are only as atomic as the server makes them.
- The clock and the wait go through `drgnx-file--now` and `drgnx-file--sleep`, which tests replace.

**Backups.** `(drgnx-file-backup FILE)` copies the file to `NAME.bak-YYYYmmdd-HHMMSS-mmm` (UTC, so the names sort in
time order) beside its truename, keeping its times and mode. Then it keeps only the newest
`drgnx-file-backups-kept` (3). It gives the backup's path, or nil for a missing file, and refuses anything that is
not a regular file.

### Names an agent gave

**Rule: a path an agent or a model supplies is resolved with file name handlers off, and then used by the name
that resolution gave.** Never check one string and open another. The rule covers an ACP tool call's `:locations`,
the `fs/read_text_file` and `fs/write_text_file` paths, a review finding, the names git lists in an agent's
worktree, the folders an agent registers, and the files of Work rows.

Why handlers must be off: with handlers on, `file-truename` looks a handler up again at every link it follows, so
checking the literal string with `file-remote-p` is not enough. An agent can plant a link in its worktree that climbs
`../` to the root and goes on to `ssh:host:`. Resolving `TREE/link/y` then loads Tramp and connects (`sudo::` starts
sudo), in the hub or in the user's Emacs. A link straight to `/ssh:host:/` is quoted by Emacs, but nothing else
is. Names ending in `.gz`, `.gpg` or an archive suffix (`a.zip/y`) reach jka-compr, EasyPG (gpg, pinentry) and
tramp-archive the same way.

Why the resolved name must be the one used: a link can go out through a remote name and come back,
`x -> ../../../../ssh:host:/../TREE/real`. Resolved with no handler, it is `TREE/real`, inside the tree, so the
check passes. `find-file` on `TREE/x` then resolves it again, with handlers on, and reaches Tramp. Opening
`TREE/real` does not. So a command that opens such a file visits it by its true name.

- `(drgnx-file-truename FILE &optional DIR)` gives FILE expanded against DIR, with `.`, `..` and every link
  resolved and no handler running. It gives nil (fail closed: outside, refused) when:
  - the result is a remote name;
  - the result is a quoted one (`/:…`). With handlers off, `/:` is a plain folder, but `file-name-non-special`
    unquotes the name once handlers are on again;
  - the links loop, or are more than the 100 `file-truename` follows (it signals "Apparent cycle").
- `(drgnx-file-inside-p FILE DIR)` says whether FILE is DIR or inside it by those true names. A name for which
  `drgnx-file-truename` gives nil is not inside.
- Code that does more with such a path binds `file-name-handler-alist` to nil around it:
  - the Work space's checks of the hub's names (`modules/tools/drgnx-work-code.el`): `drgnx-work-code-local-dir`
    (a session's folder: nil when it is, or leads to, a remote or quoted name) and `drgnx-work-code-local-file` (a
    file: its true name when that is a plain regular file inside the agent's folder or the workspace; nil for a
    device, FIFO, folder, a link out or into a loop, and a name a file name handler would read: compressed,
    encrypted, inside an archive);
  - the names it builds from them (`drgnx-work-code--paths`, the files picker's rows), a linked worktree's `.git`
    file (`drgnx-work-code--repo-of`, its first 4 KB) and the lock check of a live agent's file
    (`drgnx-work-live-file--session`).
- These commands open the true name, checked with no handler:
  - Review's RET on a finding (`drgnx-review-visit`);
  - the Work space's Enter on a file, its files picker and who is here (`drgnx-work-code-open-file`), a document of
    the map (`drgnx-work-map--open-item`) and a trail step's read (`drgnx-work-trail-open-step`);
  - the diff's Open File at Line (`drgnx-diff-visit`);
  The buffer visits the file under that name: a link's target, not the link.
- **Work, agents and AI links never open a remote name.** A session whose folder is remote has no file the Work
  space opens, searches or locks; its diffs show as text only. An agent's diff is shown in `drgnx-work-hunk-mode`
  (the side-by-side diffs and a step's hunk), which is no `diff-mode` buffer: `diff-mode` reads the names in it with
  handlers on (its syntax colouring, which-func), and its keys, VC and ediff open, apply or revert the files they
  name. Nothing in the Work space writes into an agent's folder: a rejected hunk is marked pending and the agent is
  told, queued. What the user sends an agent keeps the agent's own words (a path, a hunk's header) on one line
  (`drgnx-work-code-one-line`), so none reads as a forged header or a plan's task.
- **Agents never write a file Emacs keeps encrypted or compressed.** `(drgnx-file-sealed-p FILE &optional DIR)`
  says whether FILE matches one of these, as written or through its links:
  - EasyPG's `epa-file-name-regexp` (`.gpg`);
  - auto-compression's suffixes (`jka-compr-build-file-regexp`: `.gz`, `.bz2`, `.xz`, `.zst`…);
  - the shipped defaults of both, whatever the user's options say.

  An agent's content is plain text, and agents' names are written with no handler. Written into such a file, it
  would leave the secret unencrypted on disk (or the archive uncompressed). With handlers on it would reach EasyPG
  (gpg, pinentry) or jka-compr. The hub writes an agent's files itself, never through Emacs's handlers, and the
  editor no longer writes an agent's edit (the retired Agents view's review did, and kept this rule).
- Tests use `test/fixtures/handler-trap.el`:
  - it plants the links in a temp worktree, and the trap replaces the handlers with one that records every call;
  - a name in a `load-path` directory is Emacs looking for or loading a library (Emacs's own are `.el.gz` on
    Homebrew, Debian/Ubuntu and Fedora; a visit can autoload `image.el`): it keeps the real handlers, unrecorded;
  - `drgnx-test-visit` opens a name the way each command above does;
  - a test checks end to end in a fresh `emacs -Q`:
    `drgnx-work-names/visiting-a-link-out-through-a-remote-name-never-loads-tramp` (the visits);
  - `test/unit/work-names-test.el` holds the Work space's cases: the old Work UI's security and data-loss tests, ported
    when it went.

## Schema (`drgnx-schema.el`)

One DSL describes drgnx's data (config files today; the hub's parameters and results next). A schema is data: an atom
or a list. `(drgnx-schema-check SCHEMA VALUE)` returns nil, or `(PATH . TEXT)` for the first problem. PATH lists the
plist keys, alist keys and list indices from the top, e.g. `(:profiles "local" :command 0)`. It walks the schema, not
the data, tests every list with `proper-list-p` first (an improper or circular list is a problem, never an error)
and never quotes the value in TEXT (it may be a token). A schema that is not one signals
`(error "drgnx-schema: unknown form …")`: that is the definition's bug, so it is an error, not a problem. A PATH holds alist and map keys taken from the value (fine for ids); a problem's TEXT never does.
`(drgnx-schema-validate SCHEMA)` finds those bugs when a schema is defined rather than when data reaches it: heads, options and their value types, plist entries, `pred` arguments, bound named types, and a type that refers to itself with nothing in between. `drgnx-schema-deftype` calls it (a refused type leaves the table as it was); the config layer's and the hub's definition forms call it too. A type may name itself only inside a container.

| Form | Accepts |
|---|---|
| `any` | anything (hub: results only; see `drgnx-schema-uses-form-p`) |
| `symbol` / `keyword` | a non-nil, non-keyword symbol / a keyword |
| `string`, `boolean`, `null` | a string / `t` or `nil` / `nil` |
| `integer`, `natnum`, `number` | an integer / an integer >= 0 / any number except NaN |
| `(integer :min N :max N)`, `(number :min N :max N)` | the same within the bounds |
| `(string :max N :match RE)` | a string at most N long that matches RE (case-sensitive, unanchored: write `\\``…`\\'`) |
| `(enum V…)` | a member (`member`, so strings work) |
| `(or S…)` | a value that fits one of the schemas (`(or null S)` reports a problem inside S at its own path) |
| `(list-of S [:max N])` | a proper list of S |
| `(plist (KEY S [DOC] [:required t])…)` | an even proper list of keywords and values; no key twice; required keys present; **unknown keys are allowed** and a value under one is not walked |
| `(alist KEY-S VAL-S)` | a proper list of conses, no key twice (`equal`) |
| `(map VAL-S [:max N] [:keys KEY-S])` | a JSON object whose keys are not fixed: a keyword plist (how the hub decodes JSON) or an alist with string keys; at most N entries, no key twice. Keys are named without the colon in the path and to KEY-S |
| `home-path` | absolute, `~` or `~/…`; no NUL; not a remote name (`/ssh:host:…`) |
| `https-url` | `https://` and a host; no user info, query, fragment, blank or control character (as bootstrap; a use that needs a query makes its own `pred` type) |
| `(pred FN DOC)` | `(funcall FN VALUE)` non-nil. An unbound FN, or one that signals, **fails** (never passes); DOC is the problem's text |
| NAME | a type made with `(drgnx-schema-deftype NAME SCHEMA DOC)` (redefinable; the built-in names are not) |

Also: `(drgnx-schema-unknown-keys SCHEMA VALUE)` lists the PATH of every unknown key in every plist the schema reaches
(what the config layer reports and keeps byte for byte); `(drgnx-schema-describe SCHEMA)` gives rows
`(PATH TYPE-TEXT DOC REQUIRED)` for the generated reference (`*` in a PATH stands for any alist or map key and any
list element); `(drgnx-schema-uses-form-p SCHEMA FORM)` says whether a form occurs at any depth, through named types
(the hub refuses a `:params` schema holding `any`).

**There is one DSL.** Design 2 (the hub protocol: parameter schemas, JSON Schema for MCP) adds the forms it needs to
this file and derives its JSON Schema output from the same schema data; it does not define another. `number`, `map`,
`natnum` and `any` are here for it.

## Records (`drgnx-records.el`)

The hub's records (a session's snapshot, a transcript entry, an event's, a card's, a job's and a work node's `data`)
travel and rest as JSON, not as printed Lisp. `core/drgnx-records.el` turns a Lisp record into JSON and back by walking
the record's schema (the DSL above) and the data together. Requires only `cl-lib`, `subr-x` and `drgnx-schema`.

- `(drgnx-records-encode SCHEMA VALUE)` gives a JSON string, `(drgnx-records-decode SCHEMA STRING)` the record.
  `drgnx-records-to-json` and `drgnx-records-from-json` are the halves around the parser: the first gives a value
  `json-serialize` takes, the second reads what `json-parse-string` gives with `:object-type 'plist :array-type 'list
  :null-object nil :false-object nil` (the settings `drgnx-records-decode` uses).
- **Writing.** A keyword plist is an object. `(enum …)` and `symbol` become strings. `(alist string S)` and `(map S)`
  become objects. `(list-of S)` becomes an array, and a nil list is `[]`, never `null`. `boolean` is `true` or `false`.
  Any other nil value leaves its key out. Keys the schema does not list pass through by plain JSON rules: a string,
  a number, `t`, a nested keyword plist, a list of those.
- **Every symbol is an enum in a schema.** A symbol where no schema covers it (a key the schema does not list, a value
  under `any`) signals `drgnx-records-unknown-symbol` with `(PATH . TEXT)`: the fix is an `(enum …)` in the record's
  schema, never a wider reader. A value its schema refuses signals `drgnx-records-invalid`, also with `(PATH . TEXT)`
  (`drgnx-records-unknown-symbol` is a kind of it). A PATH is as `drgnx-schema-check` gives it.
- **Reading.** `read` is never called, and nothing is interned for a string: an enum string becomes the member it names
  and any other string is refused. A bare `symbol` or `keyword` schema reads only a symbol that already exists
  (`intern-soft`), so a record uses an enum. A key with a nil value (`null`, `false`, `[]`) is left out, so the record
  is the one the writer was given minus its nil-valued keys. The result is checked against the schema before it is
  returned. Nesting deeper than 100 levels is refused.
- **The named records**, each with a doc string (`drgnx-schema-describe` gives the reference): `drgnx-records-session`
  (the keys of `drgnx-hub--snapshot`), `drgnx-records-entry` (a transcript entry, its text joined),
  `drgnx-records-event-data` (one plist for every event kind's keys), `drgnx-records-card-data`,
  `drgnx-records-job-data` and `drgnx-records-node-data`.
- **The symbols the records carry today** (the audit), each an enum: a session's `:status` (`starting idle busy
  exited`), `:via` (`gateway direct`) and `:mode` (`queue steer interrupt`); an entry's `:type` (`user agent thought
  tool plan stop error usage notice compaction`; the last three are reserved); an event's `:verdict` (`pass fail`); a
  job's `:gate` (`review review+accept`) and the roles that key `:routes` (`implement test docs review review-long`);
  a node's kind is a column, not part of its data. Everything else the records carry is a string, a number or a
  boolean (a card's kind and an event's states are strings already).

## Config files: drgnx-config (`drgnx-config.el`)

Every config file drgnx keeps has one definition, and is read, applied and written through this layer. It requires
only `cl-lib`, `subr-x`, `drgnx-paths`, `drgnx-file` and `drgnx-schema`, so the `emacs --batch -Q` hub loads it.

**Define.** `(drgnx-config-define NAME &key file dir shape version schema default reload last-good max-bytes migrate
header doc)` returns NAME:
- `:dir` is `config` (`drgnx-user-dir`, the default), `state` (`drgnx-state-dir`) or `project` (`ROOT/.drgnx/`:
  untrusted, read-only, no last good copy, 64 KiB).
- `:shape` is `plist` (the default) or `alist`, and the `:schema`'s head must be the same. The schema is validated
  when the file is defined (`drgnx-schema-validate`). Shape `settings` is a settings file, `(HEAD :version 1
  ENTRY…)`, with the schema `(settings HEAD)`: the layer checks only its head and `:version` (no form, a newer one or
  a wrong head is a mistake), keeps its last good copy (`(drgnx-config-last-good-file NAME)` names it) and refuses
  `drgnx-config-update`; `drgnx-settings-file` reads its entries and writes it ([settings.md](settings.md), "The
  writer"). `settings.el` (config file `settings`) is the one.
- `:version` is the format this drgnx writes (1). `:reload` is `mtime` (the default: a get costs one stat, and a
  changed file is applied at once) or `start` (read at the first get, then only on `drgnx-config-reread`). Use
  `start` only where applying a change mid-session is unsafe.
- Code outside the layer never touches `drgnx-config--` names. It asks: `(drgnx-config-defined-p NAME)`,
  `(drgnx-config-definition NAME)` (the definition plist, read only) and `(drgnx-config-names &optional DIR)` (sorted;
  DIR is `config`, `state` or `project`, or a list of them). `(drgnx-config-ensure-writable NAME &optional ROOT)` is
  the pre-flight for a flow that ends in a write: it reads the file fresh and signals `drgnx-config-refused` when it
  has a mistake or is newer, so call it before the flow's first side effect (Import, Save Layout As…, a settings page
  that asks questions first) and a refusal changes nothing.
- A project file is untrusted data: it is read, never evaluated. The repo's search rules (`.drgnx/search.toml`) are the
  example: Hrafn, in the hub, reads the file itself as data at every listing and fails closed (a file that does not
  read stops the listing) rather than fall back to the defaults.
- `:last-good` (t) applies the last good copy on a mistake. `:max-bytes` (1 MiB) caps reads and writes.
- `:on-mistake` is a string saying what happens instead of using the file when it is not the last good copy or the
  defaults ("drgnx sync stops until it is fixed; nothing is changed"). The mistake notice and the reference's "On a
  mistake:" line print it; a project file with none is said to be refused.
- `:migrate` is `((FROM . FN)…)`; `:header` is the comment a new file starts with (default
  `;; drgnx: FILE (docs/reference/config.md)`); `:doc` is one line for the reference.
- Open Config File… visits the file with a buffer-local `after-save-hook` that reads it again (`drgnx-config-reread`),
  so a hand fix clears the notice at once. Listeners of `drgnx-config-changed-functions` see
  `drgnx-config-user-save` t then, and keys.eld's (`drgnx-keys--config-changed`) re-applies the keys; drgnx's own writes
  do not set it, as they apply what they write.
- Defined in a module's setup, it is undone at teardown: the previous definition comes back, or NAME is undefined,
  unless NAME was defined again since. Core files define theirs at load. `(drgnx-config-undefine NAME)` takes one
  out. `drgnx-config--defs` is in the teardown census.

**Get.** `(drgnx-config-get NAME &optional KEY ROOT)` gives the applied value, or KEY's value in it. A KEY the file
does not have (not `plist-member`, not `assoc`) gives the default's. The value is shared: do not change it. A file
is applied when it is `ok`, `newer` or `migrated`; an absent file applies `:default`. `(drgnx-config-read NAME
&optional ROOT)` reads fresh and applies nothing: `(:status :data :problem :version :unknown-keys :file :stamp)`.
`(drgnx-config-file NAME &optional ROOT)` is the path. When a re-read (or our write) changes the applied value,
`drgnx-config-changed-functions` runs with NAME (no prompts, each function guarded). Code that draws from a value
caches it and listens there instead of getting it per redisplay.

**The fallback.** A file with a mistake is never applied, in whole or in part. Its last good copy is, when
`:last-good` is t and the copy still reads well; else the default. Last good copies are kept per machine in
`<state>/config-good/NAME.eld`, written when a good read has a new stamp and its text differs. A mistake is one
problem: `(drgnx-config-problem NAME &optional ROOT)` gives `(:name :file :text :line :column)`,
`(drgnx-config-problems)` every current one (from what was applied, no I/O). Each mistake is said once: one
`*Messages*` line ("drgnx: FILE: TEXT (line L) — using its last good copy", or "the defaults") until design 5's
`drgnx-notify` exists, then a `fail` condition of the `config` source.

**Versions.** A plist file's `:version` is its format; a missing one means 1, and an alist file is always 1. The
rule for authors: **add a key, never change one.** Unknown keys are kept, so a new key needs no new format. Bump
the version only for a change of shape or meaning, and add a `:migrate` step from the old one.
- An older file is migrated in memory and applied (`migrated`). Only a user's write, or Migrate Config File…, writes
  it back: the old file is backed up first (`NAME.bak-…`), and the new one gets this format's `:version`. Nothing
  automatic writes a version change, so a machine that only starts never migrates a shared folder.
- A newer file is applied when it fits our schema (`newer`), and is read-only here. One that does not fit is a
  mistake.
- A plist file whose first element is not a keyword is format 0: only a definition with a `(0 . FN)` step reads it.

**Writers.** `(drgnx-config-set NAME KEY VALUE &optional ROOT)`, `(drgnx-config-unset NAME KEY)` and
`(drgnx-config-update NAME FN &key root (timeout 1.0))` return the new applied value. Each is a
`drgnx-file-update`: the lock, a fresh read, FN on the data (migrated when the file is older; nil when it is absent,
not the default), the write.
- They refuse a file with a mistake and a newer one with `drgnx-config-refused` (a `user-error`, and a `file-error` so its text prints without quotes; a handler for
  `file-error` catches it too), and leave it as it
  was: "FILE has a mistake at line L: TEXT — fix it (Preferences: Open Config File…) or reset it; it was not
  changed", or "FILE was written by a newer drgnx (format V; this one writes W): update drgnx here; …". A project
  file is read-only (an `error`).
- FN's result must fit the schema, else an `error`: it is the caller's bug. A result `equal` to the data writes
  nothing.
- **The surgical render.** Only the top-level plist keys or alist entries (keyed by their `car`) that changed are
  touched in the text. A changed one has its value (or entry) replaced, printed with `prin1`, or `pp` indented to
  its column when it is wider than 70 columns. A removed one goes with its blanks up to the next item (the last one
  takes the blanks before it). A new one goes after the item before it in the new data, past that item's own
  comment, else first. Comments, layout and unknown keys stay byte for byte; **comments inside a replaced value are
  lost.** Items keep their places: a result that moves items the file has is an `error`, never a rewrite of the
  whole file. An absent file gets the header and the data pretty-printed, `:version` first for a plist. The write's
  read-back (`drgnx-file-write`'s `:text` check) refuses a text that does not read back as the new data.
- From timers, filters and sentinels, pass `:timeout 0` and catch `drgnx-file-busy` (the next run writes).
- **A whole text.** `(drgnx-config-write-text NAME TEXT &key expect-stamp (timeout 1.0))` is for an editor that holds
  the file's whole text and changes it its own way (the keys editor): it replaces the file by exactly TEXT, under
  the lock, through `drgnx-file-write-text`, and returns the new applied value. TEXT must read, fit the schema, be no
  newer than this drgnx writes and fit the size limit, else `drgnx-config-refused` names the line ("the new text of
  FILE has a mistake at line L: …; it was not written"). EXPECT-STAMP is `drgnx-file-stamp` of the file as the
  editor read it (nil: it was absent); when it is given and the file's stamp is not `equal` now, the write is
  refused: "FILE changed since you opened it; nothing was written". Given, a file that has a mistake may be written
  over (the editor showed it); without it a file with a mistake is refused, as the other writers do. A file a newer
  drgnx wrote is refused either way.

**Commands** (Preferences, in the palette): Open Config File… (`drgnx-config-open`, at the mistake's line and column),
Reset Config File… (`drgnx-config-reset`: asks, keeps a backup, writes the header and the default; refused in batch;
`drgnx-config--reset` does it without asking) and Migrate Config File… (`drgnx-config-migrate`, for a `migrated`
file). The name is completed over the defined files, those with a mistake first.

**Tests** load `test/fixtures/config-fixture.el`. `(drgnx-test-with-config BODY…)` points the config and state
folders at a fresh temp root (`drgnx-test-config-root`), and sets the definitions, the applied state, the problems
said and `drgnx-config-changed-functions` back afterwards. `(drgnx-test-config-put NAME TEXT &optional ROOT)`
replaces a file as an editor would (a new inode, so its stamp changes), and `(drgnx-test-config-text NAME &optional
ROOT)` reads it.

**The packages' files** (`core/drgnx-pkg.el`, `core/drgnx-pkg-activate.el`; [packages.md](../guide/packages.md)):
- `packages` (`packages.eld`) is `:reload start`, read again (`drgnx-config-reread`) by `drgnx-pkg-manifest`,
  `-archives` and `-archive-priorities`, so each sync sees the file as it is. `lock` (`drgnx.lock.eld`) reloads on
  change. Neither has a last good copy: a mistake in either is a `drgnx-pkg-error` ("FILE has a mistake at line L:
  TEXT"), a sync stops before it changes anything, and nothing replaces the file. The lock's `:packages` entries are
  checked by `drgnx-pkg--lock-entry-p`. The schema is wider than the first sketch, so files that worked still do: a
  Git `:url` and an archive may be a path or an ssh address (strings), a priority any number, and `:rev` and
  `:lisp-dir` are known keys.
- The lock is written by `drgnx-config-update 'lock`: `drgnx-pkg-write-lock` replaces `:packages` (and takes out
  `:from-shipped`), so a comment or a key of the user's in the file stays. A sync checks `drgnx-config-ensure-writable`
  up front, so a lock a newer drgnx wrote stops it before the install. Rollback keeps a lock it cannot read or write
  in a `.bak-` copy before it puts the generation's lock back. The lock drgnx ships (`etc/drgnx.lock.eld`) is not a
  config file: `drgnx lock --ship` writes it with `drgnx-file-write`, and `drgnx-pkg--read-lock-file` checks it
  against the lock's schema.
- `generation.eld` is written with `drgnx-file-write` and `generations/current` with `drgnx-file-write-text`.
  `packages-wanted.eld` (a bare list of names, a state file) is changed with `drgnx-file-update … :on-unreadable
  'backup :timeout 0` from `drgnx-pkg--record-want`, which runs at startup: it never prompts or waits, skips a file
  another process holds (the next startup records the want), and turns an error into one message.
- **Wants and the queue** (`core/drgnx-pkg-wants.el`, loaded by `drgnx-pkg`; the batch sync needs them without the
  editor). A lock entry may carry `:wanted user`; `drgnx-pkg-manifest` reads those names as its fourth source, and
  every lock write passes each entry through `drgnx-pkg--marked` (ADD sets the mark, REMOVE clears it, anything else
  keeps the old entry's), so a rebuilt entry (`drgnx-pkg--desc-entry` after an upgrade) never drops it;
  `drgnx-pkg-ship-lock` strips it. The queue `<state>/extensions/pending.eld`, `(:next N :entries (ENTRY…))`, is
  changed only with `drgnx-file-update`: `drgnx-pkg-pending-add ENTRY` (→ the ticket) and `drgnx-pkg-pending-cancel
  TICKET` with `:timeout 0` (the editor never waits: `drgnx-file-busy` passes up), `drgnx-pkg-pending-take` (→ the
  entries; `:next` kept) by `drgnx sync --pending` while it holds `sync.lock`. `drgnx-pkg-removal-plan NAMES` →
  `(:remove NAMES… :refused ((NAME . WHY)…))` reads the modules, `packages.eld`, `packages-wanted.eld` and the lock.
- `drgnx-pkg-sync`'s `:add ((NAME . VERSION)…)`, `:remove NAMES` and `:strict` (set by either): the requested part
  of `MISSING` (`drgnx-pkg--asked`: the names and what they bring) is checked before the swap, so a failed request
  changes nothing; a strict run writes the lock and the generation even when an unrelated package is missing.
  A version asked for is a pin of its own (never soft). The order of a run is swap → quickstart → lock → snapshot →
  native compilation. `drgnx-pkg--take-sync-lock` waits under `drgnx-pkg--sync-wait` (`--wait`): another holder is a
  `drgnx-pkg-sync-busy` (a `drgnx-pkg-error`), retried every 0.5 s. Tests hook a batch child through
  `drgnx-pkg--after-lock-function` (`wait`, `held`) and `drgnx-pkg--step-function` (`native`), set by
  `test/fixtures/pkg-child-fixture.el`.
- **Progress** (`core/drgnx-pkg-progress.el`): `(drgnx-pkg-progress STEP &rest PLIST)` replaces
  `drgnx-pkg--progress-file` (the CLI's `--progress FILE`, bound in `drgnx-pkg-cli-run`) with one JSON object of at
  most 1 KiB (long lists dropped first), never failing the run, then calls `drgnx-pkg--step-function` (the child
  fixture logs each step there). `drgnx-pkg-progress-plan GENERATION REPLACES REMOVES ADDS` writes `FILE.plan.json`,
  then the plan step, before every swap: a sync computes it from its plan and the removals against the staging
  directory as loaded (`drgnx-pkg--plan-swap`, before the downloads), a rollback (and an upgrade's restore) from the
  generation against `elpa/` (`drgnx-pkg--dirs-change`). `drgnx-pkg-sync`'s `:only NAMES` (`drgnx-pkg--plan`'s
  NEWEST; a pin too old for them, its TOO-OLD, is dropped and the plan made again), `:stage` (fetch into the cache,
  write `drgnx-pkg-staged-file`, return before the swap) and `:staged ENTRIES` (exact pins with their hashes; their
  `:verified` carried into the lock) back `drgnx upgrade --only/--stage/--staged`. `drgnx-pkg-generations-in-use`
  reads `<state>/elpa-in-use/PID.eld` (live stamps only; with SWEEP the others are deleted): snapshot rotation and
  an upgrade's restore keep those generations. `drgnx-pkg--after-change` (settings index, then
  `drgnx-pkg-after-change-functions`) follows a sync, upgrade or rollback of the CLI that worked.
- **Signatures**: `drgnx-pkg-with-archive-settings` is the one place that binds `package-check-signature` to `t`,
  `package-unsigned-archives` (`drgnx-pkg-unsigned-archives`: MELPA by name or host, directory archives —
  `drgnx-pkg--directory-archive-p`, which the signed tests override — and `packages.eld`'s `:unsigned-archives`), the
  keyring and the priorities; the sync runs inside it. `drgnx-pkg--refresh` checks for gpg first and turns a failed
  check of an archive's contents (package.el only logs it) into a `drgnx-pkg-error`. `drgnx-pkg--install` writes
  `:verified t` for a file fetched from a signing archive, or a cache hit whose hash is a verified entry's (a staged
  entry is the pin of a `--staged` run). The guard (`drgnx-pkg--guard`) takes `sync.lock` around a stock install a
  user runs, never waiting (`user-error` while a sync holds it).

**The reference and the doctor.** `docs/reference/config.md` is generated from the definitions: for each, sorted by
name, its file, folder, format, reload rule, what happens on a mistake, its `:doc` and a table of its keys from
`drgnx-schema-describe`. A test fails when it is out of date, and prints the command. After a change to a definition
(or a new file), regenerate it and commit it with the change:

```sh
emacs --batch -Q -L core -L wb -L harness -L modules/tools -L modules/editor -l drgnx-config-doc \
  --eval '(drgnx-config-doc-regenerate "docs/reference/config.md")'
```

`drgnx-config-doc-regenerate` loads the sources (`drgnx-config-doc-load`) and then writes (`drgnx-config-doc-write`,
which does not load anything). Run it once in a fresh batch Emacs; a test runs this very command and compares.

`harness/drgnx-config-doc.el` finds the definitions through `drgnx-config-doc-sources`, one entry per line:
`(require FEATURE)` for a core feature that defines files at load, `(setup MODULE)` (after a `(require FILE)` for the
module's file) for files a module defines in its setup, run through `drgnx-modules--run-setup`. A port that adds a
definition appends its entry and regenerates. Every definition needs a `:doc` (a test checks).
The doctor's `config-files` check reads each non-project file fresh (`drgnx-config-read`, writing nothing), and the
core features that define files are listed in `drgnx-doctor-config-features`: a port appends its feature there too.
Tests: `test/unit/config-doc-test.el` and `test/unit/doctor-test.el`.

**The settings reference.** `docs/reference/settings.md` is generated the same way from the settings declared with
`drgnx-defsetting` (`harness/drgnx-settings-doc.el`, which loads every file under `core/`, `wb/`, `modules/` and
`harness/` with a line that starts `(drgnx-defsetting `; nothing to register). After declaring or changing one,
regenerate it and commit it with the change:

```sh
emacs --batch -Q -L core -L wb -L harness -L modules/tools -L modules/editor -L modules/ui -l drgnx-settings-doc \
  --eval '(drgnx-settings-doc-regenerate "docs/reference/settings.md")'
```

Test: `test/unit/settings-doc-test.el` runs this very command and compares, and reads the files itself to fail on a
declared setting the reference lacks.

`onboarding.eld` (state folder, an alist of step → `(:status :message :time)`, `core/drgnx-onboard.el`) is the one
state file that is not refused when it cannot be read: `drgnx-onboard--record` is a `drgnx-file-update` with
`:on-unreadable 'backup` (the file is copied aside, the step is recorded in a new one), so two processes keep their
steps and a damaged progress file never stops onboarding. `drgnx-onboard-state` reads through `drgnx-config-get`;
`drgnx-onboard--write-state` (the Welcome's first-start marker) is a plain `drgnx-file-write`. Tests:
`test/unit/onboard-test.el`.

`face.eld` (state folder, a plist, `core/drgnx-face-state.el`) is a config file read by two programs: drgnx, and
`bin/drgnx`, which finds `:variant` and `:gtk-theme` in it with `sed` before any Emacs runs. So it is printed with `prin1`
on one line (a comment header on a new file names neither key), and the schema stays as wide as what M12f-a wrote:
no version key, unknown keys allowed. A change is `drgnx-face-state-put PLIST [TIMEOUT]` (sets those keys, keeps the
rest) or `drgnx-face-state-update FN`, both a `drgnx-file-update` with `:on-unreadable 'backup`: under the lock, on a
fresh read, nothing written when nothing changed, and a file that is unreadable or not a plist is copied aside to
`face.eld.bak-<time>` before it is started again. `drgnx-face-state-write` (replace the whole plist) stays for callers
that mean it. The theme hook passes TIMEOUT 0 and skips when `drgnx-file-busy`; a failure becomes one message.
`drgnx-face-state-read` is `drgnx-file-read`, never signals. Tests: `test/unit/face-state-test.el`.

## Staged hooks (`drgnx-hooks.el`)

Work that need not happen at startup hangs on a stage and runs once, when the stage is first reached:
`drgnx-first-input-hook` (before the first command), `drgnx-first-file-hook` (first visited file),
`drgnx-first-gui-frame-hook` (first graphical frame — for a daemon, the first `emacsclient -c`). Each function
runs under its own error guard; an error is a `warn` event of notice source `hooks` (id `(HOOK . FN)`), never shown
as a prompt.

A frame cannot gain or lose its minibuffer, so turning the echo box on or off (`drgnx-look-echo-row`) replaces each
graphical frame with one like it: the same windows, buffers, points, window and frame parameters, size and selection.
The windows go in by `window-state-put` while the new frame may not have the old one's size yet, so they are shared
out by their normal sizes, which the swap first sets from the saved pixel sizes (`drgnx-look-echo--normal-sizes`):
Emacs's own can be stale after pixel-wise resizes (a folded dock section was saved with a negative one), and the put
then fails ("Cannot resize window").
`drgnx-frame-replaced-functions` runs with OLD and NEW after NEW is up and before OLD is deleted. Whoever keeps a frame
or a window in a variable moves it there (`drgnx-frame-replaced-window` finds a window's counterpart in NEW) or lets
it go, from its module's setup through `drgnx-module-hook`, so the teardown removes it. The main window stays main
(the swap clears OLD's role first, so `drgnx-frames--deleted` hands it to no other window). Today's owners: the panes'
last buffers (`drgnx-pane--last`, moved), the popup lanes (their `quit-restore` moved; a floating popup is made again on NEW
with its buffer, as its child frame goes with OLD), the agent follow window (moved), the Work map's layout motion (stopped on both frames)
and the side-by-side diffs' saved layout (`drgnx-work-code--saved-windows`: a `window-state-get` state, which
belongs to no frame, so it moves and closing the diffs puts the layout back on the new frame). A swap waits while the platform
moves the frame (`drgnx-platform-moving`), since the window manager may still be looking for it by its title.
A child frame that borrows its parent's minibuffer (a modal card, focused) uses its parent's box: `drgnx-look-echo-box`
finds the box through the selected frame's minibuffer window, so a message sent while the card has focus goes to the
status bar and the box stays hidden.

## No prompts in automatic paths (`drgnx-guard.el`)

A prompt asked from a timer, a hook or while the daemon starts has nobody to answer it, and the daemon freezes.
`drgnx-guard-mode` (on in every drgnx session) makes `y-or-n-p`, `yes-or-no-p`, `read-string`,
`read-from-minibuffer`, `completing-read`, `read-passwd`, `read-number`, `read-file-name`,
`read-directory-name`, `read-buffer`, `read-multiple-choice`, `read-answer`, `read-key` and `read-char-choice`
signal `drgnx-prompt-in-automatic-path` instead — naming the prompt and where it was asked from — when called
(`read-event` is left alone: `sit-for` uses it):

- from a timer (detected by wrapping `timer-event-handler`; commands run by a nested command loop, such as a
  minibuffer opened by a command, are not timer code);
- inside `(drgnx-automatic …)`, which `drgnx-guard-wrap` and `drgnx-guard-run-hook` (below) put around process
  callbacks and hook functions;
- while a daemon initialises — until the last `window-setup-hook` function, so `after-init-hook` and
  `emacs-startup-hook` count too.

`(drgnx-guard-automatic-p)` says whether the code running now is such a path, for code that would rather not ask
than signal (choosing a Vim stack records it as pending instead of offering to install evil).

**Code that must not ask even from a command** — a pair write's save, a buffer event's handler — runs inside
`(drgnx-with-no-prompts BODY…)` (`core/drgnx-no-prompt.el`), which returns nil when BODY ran to its end and else a
string saying what it would have asked about. It binds `inhibit-interaction` to t (every minibuffer read, `read-char`,
`read-event` and the C callers signal `inhibited-interaction`; `read-key`, which reads through
`read-key-sequence-vector` and is not stopped by it, signals `drgnx-would-prompt`), `delete-old-versions` to `keep` where it is
nil and `require-final-newline` to t where it is `ask` (so a save keeps old backups and adds the newline instead of
asking), and replaces `ask-user-about-lock`, `ask-user-about-supersession-threat` and
`userlock--ask-user-about-supersession-threat` (which `lock_file` calls from C) with functions that signal
`drgnx-would-prompt` with their reason ("notes.txt changed on disk since it was read", "… is locked by …"). The
replacements are `cl-letf` bindings inside BODY only: no global advice. The guard's own refusal in an automatic path
is caught the same way.

**Process callbacks and hooks run inside the guard.** Emacs calls a process filter or sentinel from C, so nothing
can tell it from a command; the guard is put on where the callback is handed over:

- `(drgnx-guard-wrap FN LABEL)` returns a function of any arguments that applies FN inside `drgnx-automatic`. What FN
  raises is not signalled again (no "error in process sentinel" line), the wrapper returns nil, and it becomes a
  notice of source `guard` with id LABEL ([Notices](#notices-drgnx-noticeel)): a refused prompt is a `fail` event
  ("LABEL asked a question from a process callback; drgnx refused (it would freeze Emacs)"), any other error a `warn`
  event ("LABEL: MESSAGE"), said in the echo area the first time LABEL fails (as Emacs said a failed filter); a
  repeat only counts. ERT's own signals (`ert-test-failed`, `ert-test-skipped`) pass through, so a `should` in a
  guarded callback still fails its test. LABEL names the process's purpose (`"hub events"`, `"ACP NAME"`);
  default FN printed. The debugger opens only with `debug-on-error` and a frame to show it in, the timer layer's
  rule: never in batch or in a daemon with no client.
- `(drgnx-guard-run-hook HOOK &rest ARGS)` calls each function of HOOK that way, with the label `"HOOK FN"`: one
  that fails or asks is recorded and the next still runs. The hub's `drgnx-hub-event-functions` and
  `drgnx-hub-disconnect-functions` run through it.
- Write `:filter (drgnx-guard-wrap #'NAME "LABEL")` (`:sentinel`, `set-process-filter`, `set-process-sentinel`
  likewise), with a named function. `nil`, `#'ignore` and `#'internal-default-process-sentinel` need no guard, and
  `drgnx-proc-start` wraps its own callbacks. The lint `drgnx-lint/process-callbacks-are-guarded`
  ([check.md](check.md#lints-on-the-source)) holds the sites not wrapped yet in an allowlist that only shrinks.

The model is loaded at the first catch, not when the guard loads (`drgnx-notice` requires `drgnx-guard`).

### Unsaved changes on close

`(drgnx-save-ask NAME)` (`core/drgnx-save-ask.el`) is the one question a close asks about a file's unsaved changes,
as VS Code asks it: "Do you want to save the changes you made to NAME?", answered `save` (s), `discard` (d, Don't
Save) or `cancel` (c, Escape, C-g). A close clicked with the mouse asks in a dialog where the frame can show one. It
is no command and asks only where somebody can answer (`drgnx-save-ask-can-ask-p`): in batch, under
`inhibit-interaction`, in a timer, in `drgnx-automatic` code or on the daemon's own terminal the answer is `cancel`
at once, so nothing is lost and nothing waits. `(drgnx-save-ask-discard BUFFER)` carries out Don't Save: it kills
BUFFER without asking again and keeps its text first in `drgnx-close-discarded` (the last five, newest first, as
`(:file FILE :text TEXT :time TIME)`), so a mis-click is not fatal. Close Tab asks it
([workbench](../guide/workbench.md)). NAME may be a list of names: one question for all of them ("…the following N
files?", Save All), which is how quitting asks (`drgnx-session-quit-confirm`: that one question, then the running
programs; Save writes with `save-some-buffers` unasked, Don't Save just quits; a text Don't Save drops at a quit is
not kept, the process ends) ([opening](../guide/opening.md)).

## Notices (`drgnx-notice.el`)

One model for everything drgnx tells the user. Producers post; the chrome (status bar, Notices list) and the
routes (echo area, desktop, the session file the doctor reads) read it. It is core and requires only `drgnx-guard`,
`drgnx-modules-record` and `drgnx-timer` (its clock, `drgnx-timer-now`: tests run it on `drgnx-test-with-clock`):
nothing in `wb/` or `modules/`, and it never calls UI.

**Severity and lifetime.** A notice's `:severity` is `info` (worth knowing), `warn` (degraded; drgnx works around
it) or `fail` (something you expect does not work); `ok` is only a check result. Its `:life` is:

- `event`: something happened. Kept in a ring of `drgnx-notice-event-limit` (200), oldest out.
- `condition`: something is wrong now, until its producer clears it. At most `drgnx-notice-condition-limit` (100)
  per source; past that, a new one only updates the source's `warn` condition `(SOURCE . more)`, "and N more", where N
  counts each id once, however often it is posted again. The source's own `(SOURCE . unknown)` is never held back.
- `attention`: something waits on your decision. Only a source's set makes these (below); their severity is
  `needs-you`.

**A notice** is a readable plist (it round-trips through `prin1` and `read`, so it can be written to disk) holding
only its non-nil keys: `:source :id :severity :life :text :detail :fix :command :scope :at :count :echo`.

- Its key is `(SOURCE . ID)`; an attention item's key is its ID alone, the entity you act on (`(card . 12)`).
- `:text` is one line: newlines become spaces and a leading `drgnx: ` goes.
- `:command` is a registry id, a command symbol or `(FN . ARGS)` with ARGS readable data — never a closure.
- `:at` is when that key first said that text. `:count` appears with the first repeat (absent means 1).
- `:echo`, when the producer passed it, is stored even when nil: `t` or nil overrides the echo rule, and nil on an
  attention item also keeps it off the desktop.

**The API.**

| Call | Does |
|---|---|
| `(drgnx-notify SOURCE SEVERITY TEXT &key id life detail fix command scope echo)` | Posts an event (the default) or a condition; returns its key. An event without ID uses its text, so the same text repeats as a count. |
| `(drgnx-notice-clear SOURCE &optional ID)` | Clears one notice, or all of SOURCE's events and conditions. |
| `(drgnx-notice-dismiss KEY)` | Hides an event or condition until it comes back with other text (also after a clear). An attention item cannot be dismissed: that signals. |
| `(drgnx-notice-set SOURCE ITEMS &key reason)` | Replaces SOURCE's whole attention set. ITEMS `:unknown`: see below. |
| `(drgnx-notice-define-source SOURCE &key title command stale)` / `drgnx-notice-undefine-source` | A module's own source. |
| `(drgnx-notices &key source severity life scope)` | Notices not dismissed, newest first (attention items too when LIFE is nil or `attention`). |
| `(drgnx-needs-you-count &optional SCOPE)`, `(drgnx-needs-you-items &optional SCOPE)`, `(drgnx-needs-you-unknown)` | The one "needs you" count, its items, the sources that cannot tell. |
| `(drgnx-problems-count)` | `(WARN . FAIL)`: conditions of those severities, not dismissed. |
| `(drgnx-notice-tick)` | Changes whenever the model does; memoise readers on it. |

The core sources (`drgnx-notice-core-sources`: `modules keys hooks commands bus guard hub config agents timers
terminal wb store render notice`) need no definition. A module defines its own in its setup; the definition pushes
its undo (`notice source SOURCE`), so turning the module off removes the source with its notices and its set. Any
other source is refused (`wrong-type-argument`), as are a severity or life outside the vocabulary (`attention`
included: only sets make those) and a `:command` that does not read back.

A **repeat** — the same key, text, severity and life — only counts: no tick, no hook call, no echo. Other text or
another severity at the key is a new notice (new `:at`) and lifts a dismissal.

**Sets and the union.** A source of things waiting on you sends its *whole* set whenever it learns it, so a lost
retraction cannot leave a stale item: `(drgnx-notice-set 'jobs (list (list :id (cons 'card 12) :text "j1 — Merge?"
:command '(drgnx-work-space-open) :scope "j1")))`. Items are plists with `:id` and `:text`, and optionally `:command
:scope :detail :echo`; a later item with the same ID wins, and an unchanged ID keeps its `:at`. Only a change of
ids or of what they say ticks: a source may send the same set every second. The model keeps ITEMS to compare the
next set with, so send fresh plists and do not change them afterwards. The needs-you count is the size of the
**union** of the sets, keyed by ID: an ask card that `jobs` and `questions` both hold counts once (the item with
the later `:at` shows; on a tie, the source defined first, core sources before all). `(drgnx-needs-you-count)` is
a cached integer; with a SCOPE (a job id) it is memoised until the next change. Neither allocates.

**`:unknown`.** A source that cannot learn its state (the hub went away, a recount failed) sends `(drgnx-notice-set
SOURCE :unknown :reason "…")`: its items drop out of the count and the `warn` condition `(SOURCE . unknown)` says
REASON (default "not known"), with the source's `:command`, until its next list clears it. A source defined with
`:stale SECS` that holds items and has not sent a set for SECS goes `:unknown` by itself ("not heard from in N
min"); this is opt-in, and no shipped source uses it. `drgnx-notice--check-stale` runs on every set and from the
session file's save timer.

**The `now` lane.** `drgnx-notice-functions` is called synchronously with each change, a plist `(:op OP :key KEY
:source SOURCE :notice NOTICE :added IDS :removed IDS)` holding only its non-nil keys, OP one of `post clear set
unknown dismiss undefine`. A `set`'s `:added` are the ids new to the union: not one another source holds already (one
card from `jobs` and `questions` is new once), nor one the source held before it went `:unknown`
(`drgnx-notice--was`; a hub that reconnects announces nothing again); `:removed` are the ids that left the source's
set. Each function runs inside `drgnx-automatic` with `inhibit-interaction`, so it cannot
ask. What a hook function may do: set a flag, `force-mode-line-update`, start a timer (`drgnx-timer-start`) for the
real work. An error is recorded in `drgnx-notice--hook-errors` (the last 20) with one `message` per function, and
never posted back into the model. A notice a hook function posts updates the model at once, but its own hook call
is queued and runs after the current one returns — never recursively; past 100 queued changes in one pass the rest
are dropped, with one message. The change plist is built only when the hook has functions.

**The desktop route** (`drgnx-notice-desktop.el`). `(drgnx-notice-desktop-take ITEM)` says whether an attention
item goes to the desktop: non-nil when `drgnx-notice-desktop-mode` is on and `drgnx-notice-desktop` non-nil, the
item's `:echo` is not nil, its id was not sent yet, no drgnx frame has focus (a live frame not on the initial
terminal whose `frame-focus-state` is `t`; `unknown` is not focus) and a backend is there. It marks the id sent and
queues `("drgnx: SOURCE-TITLE" . TEXT)`; the layer timer `notice-desktop` (0 s, `:core`) sends the queue off the
caller, each send under `with-demoted-errors`, so `-take` is safe inside a `drgnx-notice-functions` function. The
echo route asks it for each new item; nothing else sends. The mode puts `drgnx-notice-desktop--prune` on
`drgnx-notice-functions`: after a set change that removed ids, the sent ids are pruned to the union, so the table
is bounded by what waits now and a thing that comes back notifies again. `(drgnx-notice-desktop-send TITLE BODY)`
is the backend, asked once (`drgnx-notice-desktop--available-p`): macOS `osascript` with a fixed script and the
text as its arguments; elsewhere the freedesktop `Notify` method by `dbus-call-method-asynchronously` with no
handler, so no reply is awaited (`notifications-notify` waits for two synchronous calls); else a `message`. Tests
stub the send or `make-process`/`dbus-call-method-asynchronously`: none reaches a bus (`test/unit/core-notice-desktop-test.el`).

**The echo route** (`drgnx-notice-echo.el`, `drgnx-notice-echo-mode`; `drgnx-init` turns it and the desktop mode on
before the modules run). `drgnx-notice--echo-change` is on `drgnx-notice-functions` and queues a line per the rule
(spec §4, one test per cell): a `fail` event or condition when new; `info`/`warn` only with `:echo t`; an attention id
new to the union (`:added`) unless `drgnx-notice-desktop-take` took it (it is asked only once startup is over: what
waits at startup is old, left from an earlier session, and only counted);
`:echo nil` never, `:echo t` always. Pacing: `drgnx-notice--echo-pending` (oldest first, at most 50) and
`drgnx-notice--echo-last`; within `drgnx-notice-echo-interval` the layer timer `notice-echo` (`:core`) flushes them as
one merged line. A line waits (`drgnx-notice--echo-waiting`) while the minibuffer is active, `this-command` is set
or `(current-message)` is another message than our last line; `drgnx-notice--post-command` (`post-command-hook`,
depth 90) is `(when drgnx-notice--echo-waiting …)`, 0 conses otherwise, and shows the line with `this-command` bound
to nil. Never: `drgnx-notice--can-echo-p` (the seam tests stub) is nil in batch and in a daemon with no client frame
(held until `server-after-make-frame-hook`), and `drgnx-notice--started` is nil until `emacs-startup-hook` (depth 90)
or a daemon's first client frame, so nothing is echoed during startup; `drgnx-notice--startup-done` then queues one
line over the `fail` conditions present. A single line names the item's `:command` by its registry title and that
command's key; a merged line and the startup line name the Notices list and its key. Where notices float
(`drgnx-notice-toast-active-p`: `drgnx-notice-style` and Glitnir on a graphical frame) `drgnx-notice--echo-enqueue` hands a
`problem` or `waiting` entry to `drgnx-notice-toast-offer` (`drgnx-notice-toast.el`) and queues no line: the model is
`drgnx-notice-toast--visible` (at most three, oldest at the bottom) and `--waiting`, drawn by `drgnx-notice-toast--sync`
into pooled child frames that take no focus; the layer timer `notice-toast` removes the oldest. The echo mode going off
deletes them (`drgnx-notice-toast-delete-all`). Lines go out as
`(let ((message-truncate-lines t)) (message "%s" LINE))`.

**The session file** (`core/drgnx-notice-save.el`, `drgnx-notice-save-mode`, on in `drgnx-init`).
`drgnx-notice--save-soon` is on `drgnx-notice-functions`: unless it is already pending, it starts the idle timer
`notices-save` (2 s, `:core`), whose write sees every change made meanwhile. `(drgnx-notice--save)` writes
`<state>/notices/<PID>.eld` (`drgnx-notice-save-file`) through `drgnx-file-write` (`:fsync nil`): `(:version 1 :pid P
:emacs V :daemon D :started S :written W :notices …)`, the conditions (oldest first) then the newest 50 `warn`/`fail`
events. A notice is written without text properties and without any property that does not read back (a `:command`
that does not goes; an unreadable `:id` becomes its printed form). The first write of a session deletes
`notices/<PID>.eld` files of dead processes older than 7 days. `drgnx-notice--save-at-exit` (`kill-emacs-hook`) writes
`last.eld` the same way and deletes the process's own file; a failure there is a message. The files are written
owner-only (`:private t`, 0600): notice texts can carry paths. One file per process, so two
running Emacsen never overwrite each other. `drgnx-notice-save-pid-live-p` is the liveness test (the pid's process
name starts with `emacs` or `nidhogg`). The doctor reads the files; see "Doctor" (`drgnx-doctor-define-notices`).
Tests: `test/unit/core-notice-save-test.el`.

**The list and the mode-line pair** (`core/drgnx-notices.el`). `(drgnx-notices-show)` (command `notices`) pops to
`*drgnx Notices*`, in `drgnx-notices-mode` (a `special-mode`; `g` redraws). It is drawn through the render
pipeline's views (`wb/drgnx-view.el`, required when the list is first shown, so the rest of the file needs nothing
in `wb/`): the view type `notices-list` has a row per key (a heading, a "Nothing here." line or a notice), its SYNC
rebuilds the three sections (Needs you, Problems = conditions, Recent = events, newest first) and
`drgnx-view-sync-rows` patches only the rows whose notice (or repeat count) changed. A row is the status glyph, the
source title (`shadow`), the text and `×N`; then the `:fix` (`drgnx-status-info`); then a button for `:command` (the
registry title, else the command's name; `(FN . ARGS)` runs as `(apply FN ARGS)`) and, for events and conditions, a
Dismiss button. The list follows the model on the `now` lane with `drgnx-notices--changed`, which only starts the
idle timer `notices-list` (0.1 s, `:core`); the timer marks the view. Showing the list adds the function to
`drgnx-notice-functions`; killing the buffer removes it and cancels the timer. `notices-dismiss` (map
`drgnx-notices-mode-map`) dismisses the row at point; an attention row is refused. `core/workbench` places the
buffer in the panel; `drgnx-signal-mode` posts the bus event `notices-changed` (idle lane) from the same hook, for
followers in `wb/` and modules.

`drgnx-notice-mode-line-mode` (on in `drgnx-init`) puts `(:eval (drgnx-notice-mode-line))` in
`global-mode-string` and calls `force-mode-line-update` on each change. `drgnx-notice-needs-you-text` (`◐ N waiting
on you`), `drgnx-notice-problems-text` (`✕ F`, `⚠ W` or both) and `drgnx-notice-mode-line` (the two joined) are
memoised on the model's tick, the glyph table and the model's table (`eq`), so a read allocates nothing; each is a
`mode-line` button (`drgnx-ui-button`). A click on the needs-you count runs `drgnx-notice-needs-you-click`: with
every item from one source it does what the newest item's `:command` says, else it opens the list; the problems
count opens the list.

**Core producers** (they load the model on their first post, so none needs it at startup; none ever signals):

| Source | Posts | Id |
|---|---|---|
| `keys` | After each `drgnx-keys-apply`, `drgnx-notice-clear` of the source, then one `warn` condition per entry of `drgnx-keys-last`' `:problems` (a keys.eld mistake, an unknown profile, a binding that could not be made). `warn`, so never echoed. `drgnx-keys-problems` stays the input list. | the problem text |
| `hooks` | A `warn` event for an error in a staged-hook function (`drgnx-hooks-run-once`): `HOOK: FN: MESSAGE`. | `(HOOK . FN)` |
| `commands` | Nothing yet. `drgnx-commands-problems`, which nothing wrote, is gone; a registry problem is a `commands` notice. | |
| `timers` | A `warn` event per failing timer, `timer KEY (FN) failed: ERROR` (a debounce failing after every pause only counts), and a `warn` condition when the layer stops a timer at its `drgnx-timer-failure-limit`-th failure in a row: `timer KEY (FN) stopped after N failures: ERROR`, with a fix line. The condition is cleared when KEY starts again. `timers-report.eld` and the doctor's `timers` check are unchanged. | the event `(failed . KEY)`, the condition the timer key |
| `terminal` | `drgnx-tty-fallback-notify`: a `warn` condition per line of `drgnx-tty-fallback-problems` for a frame's terminal; lines that stopped being a problem go, other terminals' stay. | `(TERMINAL . LINE)` |

The terminal modules still push their own caught errors to `drgnx-hooks-problems` (terminal mode is frozen); only
staged-hook errors are notices.

**Cost** (allocation is the gate; `test/unit/core-notice-test.el`, byte-compiled): a count read 0 conses; a new
event 14 (22 with one hook function); a repeat 1 (its key). Replacing three sets of 40/40/20 items (80 ids) in
which three items change and three ids come and go, then reading the count, 250 conses (gated at 275; the wall
time, about 55 µs, is a perf number and not tested).

**Tests** use `test/fixtures/notice-fixture.el`: `(drgnx-notice-test-with-model BODY…)` starts BODY on an empty
model and sets the model it found back afterwards, variable by variable (`drgnx-notice-test--variables`), with
`set`; `drgnx-notice-test--alloc` counts the conses a byte-compiled body allocates (the fewest of 3 warm runs).

**What stays a message.** A `message` that is the direct reply to a command just run stays one. A reply that comes
later (a sentinel or hub callback of a command the user ran: Save Workbench, Show Changes' fetch, Reload Environment,
an agent's stop, answer or send) is a reply too: post it with `:echo t`, after clearing its key so a second run says
it again (a repeat only counts), or `user-error` on a synchronous path. Never a silent `warn`. Anything drgnx says on
its own (a filter, sentinel, timer or hook: a state file that did not save, a startup restore that failed, a hook
function that signalled) is a notice, with the severity and lifetime of the table above, so it shows in the Notices
list and, when it matters, once in the echo area. The core sources in use are `config` (state files, the shell
environment, packages, trust), `keys` (modal engines and key hooks), `agents` (agent sessions, jobs, the AI probe),
`hub` (the mirror of the agent hub), `render` (the views'), `guard` and `wb` (the workbench: restore,
monitors, panes, rules). The lint `drgnx-lint/echo-messages-only-fall` (`test/unit/lint-echo-test.el`, see
[check.md](check.md)) counts `(message "drgnx` in `core/` and `wb/` per file against a table that can only fall: what
remains is a command's reply, a line of a process with no notice model (the hub, the sandbox plumbing, the MCP
bridge), or the last resort of the recorder itself.

## The global map in layers (`drgnx-keys.el`)

drgnx installs a composed global map (`use-global-map`): `drgnx-keys-user-map` (your keys), `drgnx-keys--profile-map`
(the profile's, refilled by every apply), then `global-map`, which drgnx never writes. Nidhogg's
`nidhogg-define-key-redirect-function` (`drgnx-keys--redirect`) sees every `define-key`, Lisp or C: a write that is
yours (`drgnx-keys--yours-p`: your Lisp files while they load, an after-load body you registered, `drgnx-keys-mine`, a
keyboard command, `M-:`, `emacsclient --eval`) goes to your map and is recorded in `drgnx-keys--yours` (key → definition
and source file); any other write goes to `global-map`, and none lands in the composed map or in a profile prefix map.
`drgnx-keys--paths` maps every layer's keymap to its key path for the redirect. A guard on `post-command-hook` puts the
composed map back when a command left another one current, saying so once.

`drgnx-keys-resolve` is pure. `:yours` is its top layer: a profile binding on a key of yours (or under a command of yours
on a prefix) leaves `:bindings` for `:held` and the conflict says so; `global-map` is read live. Every global conflict has
`:verdict`, the text `key-binding` must answer (`drgnx-keys--def-text`: a lambda is "a lambda"), which the matrix and
`drgnx-keys/the-sheet-says-what-key-binding-answers` compare with the real lookup. A write of yours marks the record
stale; `drgnx-keys-settle` applies before the sheet, the key labels or the tty table read it. When a Lisp file of yours has loaded
again (`after-load-functions`, `drgnx-keys--loaded`), the keys it bound before and not in this load go; keys from the
keyboard stay. A load whose file name (without directory and extension) is none of your files' names, as loaded or as
true names (`drgnx-keys--source-names`), is passed by without asking the file system (a remote name, a package).
Emacs functions that read the variable `global-map` (`drgnx-keys--global-readers`) run with it bound to the composed map.
The tty fallback and the Keyboard Shortcuts editor take `drgnx-tty-fallback-global-map` (your map over `global-map`) as
what is taken. The user guide is `docs/guide/keys.md`; the checks are `test/unit/core-keys-test.el`,
`test/unit/keys-matrix-test.el` and `test/tty/keys-test.el`.

## Command registry (`drgnx-registry.el`)

Every command is registered once, without keys:

```elisp
(drgnx-command-define 'palette
  :category "View" :title "Command Palette"
  :command #'drgnx-palette :menu '("View") :doc "Every command by name, with its key")
```

Keys: `:title`, `:category`, `:command` (required), `:scope` (`app` default, `editing` or `window` — which key-profile
layers key it), `:map` (the keymap its keys go into by default: nil for global, a keymap symbol, or
`(FEATURE . KEYMAP)` for a keymap that exists once FEATURE loads), `:menu` (menu-bar path), `:context` (right-click
contexts), `:context-first`, `:icon` (an icon name from `etc/icons` for the palette row, in place of its category's), `:doc` and `:when` (a predicate: the command is offered only while it holds).
Redefining an id replaces it. **Keys come from key profiles** ([keys.md](../guide/keys.md)); the active keys of a command
are in its `bound` slot, which every surface reads. The entries keep the ids of the gryphn layer's registry, which
this is ported from.

**Undefining.** `(drgnx-command-undefine ID)` removes a command from the table and the order (it returns ID, or nil
when there was none). A `drgnx-command-define` made by a module's setup pushes its own undo (see "Teardown" under Modules):
if the table still holds that very definition, the one it replaced comes back (keeping its bound keys and its place
in the order), or the command goes when it replaced none. Definitions of one id form a chain, so the undos are safe in
any order: tearing down the first of two modules that defined an id leaves the second one's entry alone and the second
one's teardown does not bring the first one back; a definition made outside a setup (a user's `config.el`) is never
touched. A library a setup `require`s registers for itself and stays until restart.

**How keys and menus follow.** The registry is the one source: after a batch of teardowns
`drgnx-modules-after-teardown-functions` runs `drgnx--after-teardown`, which calls `drgnx-keys-apply` (it puts back
Emacs's own bindings first, then binds what the registry still holds, so a removed command's keys are free again and
nothing a user bound is touched) and `drgnx-surfaces-refresh`.

## Surfaces (`drgnx-surfaces.el`, `drgnx-palette.el`)

Generated from the registry, never written by hand, showing the keys of the active key profiles: the menu bar,
right-click menus (contexts via `drgnx-surfaces-define-context`), which-key labels (when which-key is present),
the **key sheet** ("Keyboard Shortcuts", `*drgnx keys*`), a markdown cheat sheet (`drgnx-surfaces-export-markdown`), "next time:
KEY" tips after a command run from a menu or the palette, and the **command palette** (`C-S-p` in every profile): every available
command as "Category: Title" with its key and description beside it, through the normal completion UI.

The title row's menu bar (`modules/ui/drgnx-menubar.el`) is the one surface with a layout file: `etc/menus.eld` lists
each of the eight menus as groups of registry ids (and `(:sub TITLE ID…)` submenus); the titles and keys still come from
the registry and the profile, and each menu is made when it opens (`drgnx-menubar-keymap`). A command's `:menu` path
adds it to the end of the menu of that title (`:also` maps other names, Options to File ▸ Preferences). The title row
opens a menu with `x-popup-menu` under its title; `drgnx-menubar-mode` puts the same menus in the menu-bar keymap
(`:filter`s), which the macOS system menu bar and Emacs's own menu bar read.
A module adds a section to the key sheet by putting a function on `drgnx-surfaces-cheatsheet-sections` (it returns
`(TITLE . LINES)` or nil); the sheet inserts each one after "Key problems". Quitting asks once about programs still
running: each function on `drgnx-session-running-functions` returns the names to list (the terminal modules' own),
errors are ignored, and live processes are added.
With `extra/completion` on and Glitnir active it floats: the category `drgnx-command` is in
`vertico-multiform-categories`, which turns on `vertico-buffer` with `drgnx-palette-frame--display`
(`core/drgnx-palette-frame.el`) as its display action. The action returns the root window of drgnx's own reused child
frame; vertico shows the minibuffer buffer itself there, so the prompt, the text and the candidates float while the
minibuffer window and focus stay in the editor frame. `vertico-buffer` restores nothing in that window on exit, so
`minibuffer-exit-hook` runs `drgnx-palette-frame-hide` (hide the frame, clear the dedication and window parameters, show
a plain buffer); the module's teardown deletes the frame. `vertico-count` follows the window's height, so the action
gives the minibuffer buffer (not the stand-in buffer `vertico-buffer` passes it and kills) the palette's 32 px rows and
makes the window `vertico-count` + 2 of the lines `vertico-buffer` counts there (`default-line-height`). The frame's
modal chrome (its border, the ring a high-contrast theme draws 2 px, and the look's elevation) is
`(drgnx-palette-frame-modal-chrome PARENT)`, which every modal card uses too. See `docs/guide/palette.md`.

**One key label.** `(drgnx-surfaces-key-label CMD-OR-ID &key context any short)` is the only function that turns a
command's key into text: the key sheet, the menus, the palette, the tips, the start page, the top line and the
Agents list's New Agent Session hint all call it.
CONTEXT nil gives the key as the selected frame's terminal can send it (`drgnx-surfaces--here`, applied once, so a
chord is never rewritten twice), `menu` the form that is right in every buffer (`drgnx-surfaces--always`), `plain` the key
as written (the markdown export). ANY falls back to `where-is-internal` when the profile binds nothing; SHORT drops the
" (in MAP)" suffix. It returns nil without a key; `drgnx-surfaces-key` is the wrapper that returns "" (PLAIN is the
context). `drgnx-surfaces-starter-commands` is the one list of the three keys everyone shows (Quick Open, the
palette, the key sheet) with what each does: the start page uses it as it is, the top line takes its ids and keeps
its own short labels.

**Run hook and usage counter.** `drgnx-surfaces-run` (what the palette and the menus call) runs
`drgnx-surfaces-run-functions` with the command id after the command ran; an error in a member is swallowed. The
first member counts the run: in memory only, so a run costs nothing noticeable. The counts are written at idle, at
most once a minute and at exit, never prompting (one idle timer under the key `surfaces-usage`, `drgnx-timer-soon`
with `:idle t`: a burst of runs makes one write per pause; the exit hook cancels it and writes), to `command-usage.eld` in the state dir
(`drgnx-shortcuts-usage-file`): `((ID COUNT (DAY . N)…)…)`, with the per-day counts (`time-to-days`) of the last 7
days. The file stays on your machine; it feeds the suggestions of the Keyboard Shortcuts editor ("you ran X 12
times this week; give it a key?"). Read it with `drgnx-surfaces-usage-count` and `drgnx-surfaces-usage-week`.
The file goes through the file layer: the write is `drgnx-file-update` with `:on-unreadable 'backup` and `:timeout 0`
(the exit write waits up to a second), so a busy lock (another drgnx writing) keeps the counts dirty and the timer tries
again, quietly. A file that cannot be read, or has malformed entries, is copied aside once (`NAME.bak-…`) before the next
write replaces it; any other failure is one message. The last writer wins.

**Removing what a command added.** The palette, the key sheet, the cheat sheet and the right-click menu are computed
from the registry on each use, so an undefined command is gone from them at once. The menu bar and which-key are
written, so they are undone explicitly. `drgnx-surfaces-build-menus` remembers what it added, per command id: the item
(a claim on its menu path and title, `drgnx-module--claim`, so two commands sharing a title in one submenu go in either
order), the binding it replaced and the submenus it had to create. A command that is no longer the registered one
(undefined, or defined again) has its item taken out, newest first: a replaced item is put back in its place, a submenu
made for the item goes once empty, and an item someone else replaced or removed since is left alone. Every other
item is replaced where it stands (`easy-menu-add-item` keeps the position, and refreshes `:keys`), so nothing untouched
moves behind an item someone else added meanwhile. `drgnx-surfaces-apply-which-key` already removes its previous labels
on every refresh. Right-click contexts: `(drgnx-surfaces-undefine-context CONTEXT)` removes one;
`drgnx-surfaces-define-context` called from a setup claims the context (the same claims as the option and key helpers),
so two modules defining one context, and a user's own definition on top, undo in any order.

## Modules (`drgnx-modules.el`)

```elisp
(drgnx-module-define 'core/basics
  :doc "Quiet, predictable defaults and the basic file and view commands."
  :stage 'startup
  :setup (lambda () …))
```

Module files are `modules/<category>/drgnx-<name>.el`. Stages: `startup` (during `drgnx-init`) and `idle` (once
Emacs is idle, one idle tick per module; a module something started before its tick keeps running, as a second setup
would tear down what it made). Each setup runs under its own error guard and is timed; a file that fails to load is reported as
a module too. "Help: Module Report" (`drgnx-modules-show-report`) lists stage, milliseconds and errors. Flags,
settings, doctor checks, more stages and the modules index come with M4.

**modules.eld** is a config file (`drgnx-config-define 'modules`, format 2, read at start, last good copy kept; the
reference is `docs/reference/config.md`). `(drgnx-modules-read-state)` is `(drgnx-config-get 'modules)`: what this Emacs
applied at its start, or after its own write. Every writer goes through `(drgnx-modules-update-state FN)`
(`drgnx-config-update`): FN gets the file as it is now, under the file's lock, so a change another Emacs (batch
onboarding, a second daemon) just made is kept, and only the keys FN changed are written. `drgnx-modules-toggle`,
`drgnx-modules-set-enabled`, `drgnx-modal--set-enabled`, `drgnx-onboard-apply-preset` and the theme write
(`drgnx-look-load-theme`, onboarding) use it; a flow with a side effect before its write calls
`(drgnx-config-ensure-writable 'modules)` first. A modules.eld with a mistake or one a newer drgnx wrote is never
written (`drgnx-config-refused`); an older one (format 0, a bare list; format 1) is migrated in memory and written as
format 2 by the first write, after a backup. A malformed `:external` entry is not a file mistake: that module is
reported failed (`drgnx-modules--external-ok-p`). The Modules list reads the "Next start" column from the file, fresh.

### Teardown: the cleanup stack (`drgnx-modules-record.el`)

A module can be turned off while Emacs runs. While its setup runs, `drgnx-modules--current` names it, and each call
that changes global state pushes its own undo onto the module's cleanup stack (the shape of buttercup's cleanup
stack — the code that knows what it changed knows how to change it back):

```elisp
(add-hook 'find-file-hook #'drgnx-blame--maybe)
(drgnx-modules-push-undo "hook find-file-hook drgnx-blame--maybe"
                         (lambda () (remove-hook 'find-file-hook #'drgnx-blame--maybe)))
```

- `(drgnx-modules-push-undo LABEL UNDO)` records only during a setup, and only the setup's own code: the top level
  of a library the setup loads registers for itself and stays (`require` cannot be undone; the code stays loaded
  until restart). "Own code" means the `load-file-name` the setup began with — the startup stage itself runs
  inside a `load` (`init.el` calls `drgnx-init`), so "a load is in progress" cannot tell the two apart; a nested
  `load` or `require` binds `load-file-name` anew (`drgnx-modules--recording-p`). Outside a setup it costs one
  variable test. LABEL is a short description for reports; UNDO, a function of no arguments, first checks that the
  state is still what this module set and changes nothing otherwise — it never removes what someone else added
  since.
- Whatever runs synchronously inside a setup pushes onto the module whose setup runs — including another owner's
  hook functions it runs (a nested stage's `drgnx-modules-after-stage-functions`) — and a module whose setup is run
  from another's records onto its own stack. Code a setup defers (`eval-after-load`, a timer) runs outside it
  and records nothing unless it names its owner (`drgnx-modules-with-owner`, below). That holds also when the
  deferred code runs *inside* a setup: `eval-after-load` forms that a setup's `require` triggers belong to nobody
  (see the safety net).
- `:teardown` in `drgnx-module-define`: a function for what the stack cannot see (a theme, live frames' parameters,
  a mode turned on in live buffers, a sub-module's own state), or `restart`: the module is not turned off while Emacs
  runs, only at the next start. Anything else is an error when the module is defined, so the function must be
  defined before the `drgnx-module-define` form.
- `(drgnx-module-teardown NAME)` runs the module's `:teardown`, then its stack last in first out inside
  `unwind-protect`, each undo under its own error guard, and forgets the stack; the status becomes `off`. It returns
  the problems (nil when clean) — a failed undo is named by its label, a failed `:teardown` by `teardown` — and never
  raises. A module that is not running does nothing, and so does a `:teardown` that tears its own module down
  again. A `restart` module (and an external one) stays running and returns `("restart")`. After a batch of
  teardowns the caller runs `drgnx-modules-after-teardown-functions` once.
- A setup that does not finish — an error, a quit, a throw — is rolled back: the undos it pushed run, newest first.
  After an error the module is `failed`, with the error and any undo problems in the report; a quit or a throw goes
  on after the rollback.
- Running a module that is already on tears it down first (its `:teardown`, then its stack), so no undo is left
  behind; a `restart` module is set up again on top, as before, and keeps its earlier undos. That teardown does not
  run `drgnx-modules-after-teardown-functions`: the setup registers its commands again at once, and `drgnx-modules-run`
  runs `drgnx-modules-after-stage-functions` (keys and menus apply) once after the whole stage, so a hook per re-run
  would only add a second full keys resolve while the registry is half rebuilt. Whoever tears down on purpose
  (Preferences, the batch teardown) runs the after-teardown hook once.
- Preferences: Modules calls `(drgnx-modules-turn-off MODULE &key dependents)` and `(drgnx-modules-turn-on MODULE)`
  (`core/drgnx-modules.el`; user guide: `docs/guide/modules.md`). Turn-off returns the running modules that
  `:requires` MODULE, doing nothing, unless `:dependents t`: then it tears them down deepest first, then MODULE, runs
  the after-teardown hook once and writes MODULE with `drgnx-modules-set-enabled`. If MODULE is `restart`, or a
  running dependent is, it only writes (nothing torn down; the dependents wait for it at the next start). Turn-on
  writes it and, when the report shows the module's stage has run, calls `drgnx-modules--run-one` (which checks
  packages and requirements) and runs `drgnx-modules-after-teardown-functions` (not the after-stage hook, whose
  subscriber skips `startup`) so keys and menus follow whatever the stage. Neither prompts; the question "Also turn off X, Y?" belongs to the
  command `drgnx-modules-list-toggle`, which then saves the choice as the Settings page saves a value
  (`drgnx-settings-editors-commit` of each module setting that changes) and applies it through the settings'
  `:apply` (`drgnx-modules--settings-apply`), the path the Extensions view's Built-in rows take, so the two never
  disagree: turning a module back on also brings back the dependents that went with it. `drgnx-modules-toggle`
  (onboarding) only writes.
- `(drgnx-modules-retry-waiting)` runs the setup of every module waiting for packages (status `missing-packages`)
  whose packages now load, and returns them; live activation calls it after an Extensions job installed packages
  (`modules/tools/drgnx-extensions-live.el`, [Extensions](extensions.md#live-activation)).
- Teardown and rollback run in automatic paths: they never prompt. Undos and `:teardown` run with
  `inhibit-interaction` bound, so one that would ask fails at once and is reported. Every undo checks before it
  changes anything, so off, on, off is the same as off once, and two undos of the same thing (a `:teardown` that
  calls a sub-module's off function, then the stack) leave it undone once.

#### Workbench registries (`wb/`)

The workbench's registries push their own undo, so a module that defines a section, a tab, a rule, a place or a
bus subscription in its setup leaves none behind. Each undo changes the entry only while it is still the one this
module defined; a definition that replaced an entry puts the previous one back instead of removing it. Each
definition claims its target with the helpers' claims (`drgnx-module--claim`, `drgnx-module--release`: a section by
name, a tab by area and name, a rule by matcher, a place by name), so two modules that define the same one end where
they started whichever is torn down first.

| Define | Undo (also callable on its own) | Open panes |
|---|---|---|
| `drgnx-wb-define-section` | `(drgnx-wb-undefine-section NAME)` | the section's dock window closes (focus leaves it first); the dock keeps its other sections. A restored previous section shows again the next time the dock is shown. |
| `drgnx-wb-define-tab` | `(drgnx-wb-undefine-tab AREA TAB)` | where the area shows the tab it shows the next tab in the same window (the one before for the last tab), or hides when it was the only one; the tab row is redrawn and the frame's saved buffer for the tab dropped. A restored tab replaces the module's placeholder in a window that shows it. |
| `drgnx-wb-place` | `(drgnx-wb-unplace MATCHER)` (`equal`) | none: rules decide only where a buffer goes next. |
| `drgnx-wb-define-place` | `(drgnx-wb-undefine-place PLACE)` | none. A rule that still names an undefined place sends its buffers to the editor, with a one-time message. |
| `drgnx-signal-subscribe` | `drgnx-signal-unsubscribe` | none. A count per (event, function): each module's subscription holds it and the last release unsubscribes. A function already subscribed by code that records nothing (a mode, the user) is never unsubscribed by a module. A subscription re-made outside a setup (a mode switched off and on by the user) while a module holds one is unsubscribed with the module's last release. |

The `add-function` on `after-focus-change-function` (Explorer and Buffers panel) pushes its `remove-function`
beside it, by the advice's name. Areas (`drgnx-wb-define-area`) are not undone: they belong to the workbench.

The status bar's segments (`modules/ui/drgnx-statusbar.el`) work the same way: `drgnx-statusbar-define-segment`
in a setup claims the segment by id and pushes its undo — the segment it replaced back, or
`(drgnx-statusbar-undefine-segment ID)` — only while the id still holds the definition made there. Defining and
undefining both bump the epoch `statusbar`, which the bars' memo is keyed on, so every bar is drawn again.
`drgnx-statusbar--segments` is in `drgnx-modules-fingerprint-registries`.

#### Helpers that undo themselves (`drgnx-modules-helpers.el`)

Four changes a setup makes to global state are done through a helper that makes the change and pushes its own
undo. Each undo runs only while the state is still what this call set, so it never removes what the user, a theme
or another module put there since. Outside a setup a helper only makes the change.

| Use | For | Undo |
|---|---|---|
| `(drgnx-module-set VAR VALUE)` | another package's option, instead of `setq`, `setopt` or `setq-default` | puts the old value back (VAR unbound again if it was) |
| `(drgnx-module-alist-put VAR KEY VALUE)` | one key of an alist such as `auto-mode-alist`, `major-mode-remap-alist` or `default-frame-alist`, instead of `setf alist-get` | puts the old entry back, or removes KEY when there was none |
| `(drgnx-module-face-spec FACE SPEC)` | a face's default spec, instead of `face-spec-set` | puts the previous default spec back |
| `(drgnx-module-define-key MAP-SYMBOL KEY DEF)` | a remap or a mouse/chrome event in a global map such as `global-map` | puts the previous binding back, or removes the entry |

- **Claims in settings.** In a setup, `drgnx-module-set`, `drgnx-module-alist-put` and `add-to-list` are the
  module's claims on the variable (layer G1 of the settings, [settings.md](settings.md), "Module claims and the
  resolver"). An option's value goes through theme `drgnx` and applies only where drgnx's layer is Emacs's winner:
  a value saved with Customize, set by `use-package :custom` or your Lisp, or given in `settings.el` stays, and the
  module's is kept behind it. An alist key or list element goes in directly, as below, until `settings.el` has an
  entry for the variable; then the entry's `:merge` decides (`replace` leaves the module's key out, `alist` keeps
  it). The undo drops the claim and resolves again.
- `drgnx-module-set` on a plain variable (bound, no standard value) sets through the variable's custom `:set` function
  when it has one, else `set-default`, and the undo goes through the same setter, so a `:set` that does more than
  store runs again on the way back. The undo runs while the default value is still the one stored (what a setter
  stored, which can differ from VALUE). On an option the theme does both: the `:set` runs at the push and again
  when the undo puts the layer below back, while the value is still the one drgnx left.
- `drgnx-module-alist-put` compares keys with `equal` (an `auto-mode-alist` key is a string) and replaces the alist
  instead of changing it, so a list shared with the original value is never mutated. It stores through the
  variable's custom `:set` function too, and an alist that is not loaded yet counts as empty. A hook or an advice
  has its own helper.
- `drgnx-module-face-spec` touches only the face's default spec (`face-defface-spec`); what the user customized or a
  theme set lives apart from it and is never touched. `face-spec-set` recalculates the face, so an attribute set
  directly with `set-face-attribute` is wiped by it (at the set and again at the undo): give such a face its look
  through the spec.
- `drgnx-module-define-key` binds in the keymap object, never rebinding the variable, and looks at the map's own
  entry (not its parent's). A keyboard key signals an error: typed keys come from the key profiles
  (`keys/*.eld`). Allowed: `[remap CMD]`, the chrome (`menu-bar`, `tool-bar`, `tab-bar`, `tab-line`,
  `header-line`, `mode-line`, scroll bars, fringes) and any key whose last event is a mouse or wheel event.
- **Two modules, one target.** Each helper claims its target (the option, the alist key, the face, the key in the
  map) and remembers what it found there. Tearing the modules down in any order ends where they started: an undo
  that is not the newest claim leaves the live value alone and hands what it found to the claim above it; the
  newest one restores, if the value is still what it set (so a change by the user stays). A claim is dropped only
  by its undo, so a module that is never torn down (a `restart` module) keeps its claim until restart.
- The undo compares with `equal`: a list stored by reference and changed in place later still equals itself, so the
  undo overwrites that change. Do not mutate a value you gave `drgnx-module-set`.
- Outside a setup the helpers make the change and nothing else (no label, closure or claim).

#### Hooks and advice: `drgnx-module-hook` and `drgnx-module-advice`

A global hook function or advice a module adds goes through a paired helper (Doom's `add-hook!` and `defadvice!`
shape). It defines the function with a name and an owner, adds it, and pushes its removal, which is what
AGENTS.md asks of every global hook and advice ("named, with an owner", no lambdas).

```elisp
(drgnx-module-hook 'find-file-hook maybe ()           ; defines drgnx-editor/blame--maybe
  (drgnx-blame--check))
(drgnx-module-hook '(text-mode-hook prog-mode-hook) enable () :depth 90 (drgnx-blame-mode 1))
(drgnx-module-advice 'save-buffer :after refresh (&rest _) (drgnx-blame--refresh))
(drgnx-module-unhook 'find-file-hook maybe)           ; early, e.g. when a mode turns off
```

- The function is `drgnx-<module>--<NAME>`, the module being the one the file's `drgnx-module-define` names (the
  file's forms are read at macro-expansion time, so comments and strings never count; cached by the file's mtime) or
  `:module NAME` (a symbol) first in the body. NAME is a plain symbol and is used once per module file: the same
  NAME for two helpers is an error at expansion. `:depth N` goes to `add-hook` (`drgnx-module-advice` refuses it).
  HOOK is evaluated: a symbol or a list of symbols; SYMBOL and HOW of an advice are evaluated. The advice is named
  by its function (`advice-add` name property), so equal NAMEs in two modules never replace each other.
- Running a helper again changes nothing. The undo takes the function off only when no claim on it is left: the
  helpers use the claims of the section above (target: the hook and the function, or the advised symbol and the
  function), so two modules adding the same named function tear down in either order, and a function that was on
  the hook before the module added it stays. `drgnx-module-unhook` and `drgnx-module-unadvise` drop the calling
  module's own claim early (its teardown then has nothing left to do); another module's claim keeps the function in
  place. Outside a setup the helper adds and records nothing; a name is a symbol, never a lambda.
- The safety net of the cleanup stack (below) records raw `add-hook` and `advice-add` calls a setup makes. It
  skips the helpers' own changes: every claim-aware helper (these two, and `drgnx-module-set`,
  `-alist-put`, `-face-spec`) makes its change inside `drgnx-modules--quietly`. A raw call is a fallback; use the
  helper.

#### Subscribe, don't hook

A module does not add its own function to `window-buffer-change-functions`, `window-size-change-functions`,
`window-state-change-functions` or `window-configuration-change-hook` (globally or buffer-locally), and does not call
`get-buffer-window` with a second argument to find out whether a buffer shows. The workbench state store watches the
windows once and tells subscribers what changed; a module subscribes to the events it needs. The lint
`drgnx-lint/modules-subscribe-instead-of-window-hooks` (`test/unit/lint-state-test.el`) reads every file under
`modules/` and fails on such a site that `test/lint-state-allowed.eld` does not name. Each entry there is
`(:file F :what W :why STRING :until TASK)`: the sites that exist today, each with the task that moves it. The task
that moves a site deletes its line, because `drgnx-lint/no-stale-allowlist-entries` fails on an entry that matches
nothing. A new site is not added to the list; it subscribes instead.

The Live view is such a consumer (`drgnx-live--subscribe`, from the module's setup): `drgnx-live--shown-again` on
`windows-changed` and `drgnx-live--resized` on `pane-resized`, both on the `idle` lane. Each takes the windows of the
event's frame that show a Live view (not only the window the event names: an idle subscriber gets one event per
frame and kind, the last, so a divider moved between two editor windows names only one of them), remembers the window
in `drgnx-live--seen-window`, and acts: resume the screencast, or restart it at the window's width.
`drgnx-live--window` returns the remembered window while it is live and still shows the view, else the first window
of `drgnx-state-windows` that does.
### A run's end

A module's setup run has a token (`drgnx-modules--runs`). It ends when the module is turned off, when its setup is
rolled back, and when its setup runs again while the token is still there (a `:teardown 'restart` module run again).
`drgnx-modules--end-run MODULE` drops the token and then calls each function of `drgnx-modules-run-end-functions`
with MODULE, under `condition-case` and with `inhibit-interaction` t; a failure becomes a problem
`"run end: FN: MESSAGE"` in the teardown's, the rollback's or the new run's problems, and the next function still
runs. `drgnx-timer.el` adds `drgnx-timer-cancel-owner` at load: **a module's layer timers die before its `:teardown`
runs**, whether the setup, deferred work (`drgnx-modules-with-owner`) or a later hook with `:owner` started them,
and their keys leave the table. A timer owned by a buffer or a process is not the module's and stays.

### The safety net: what a setup reaches through Emacs's own doors

Code a setup reaches that does not push its own undo — wb modes, the setup functions of `wb/` libraries, packages'
mode functions — is recorded anyway. For each setup's extent only (`drgnx-modules--with-recorder`, inside
`drgnx-modules--run-setup`), drgnx advises five functions and removes the advice in `unwind-protect`, also after
an error, a quit or a throw (a second quit during the removal is held off). Outside a setup nothing is advised and
no call goes through the net; what stays is two properties `advice-remove` leaves on each advised symbol's plist
(`function-documentation`, `defalias-fset-function`), which change nothing.

| What the setup does | Recorded when | Undo (each checks first) |
|---|---|---|
| `add-hook` on a hook's global value | the function was not on it before | `remove-hook`, if it is still there |
| `advice-add` | `advice-member-p` was nil before | `advice-remove`, if still there |
| `add-to-list` on a list's global value | the element was not a member before (same test as `add-to-list`) | remove that one element, if still a member; others' additions stay |
| `eval-after-load` (also what `with-eval-after-load` expands to) | the function it adds was not in the feature's `after-load-alist` entry before | removed from the entry, if still there; others' forms stay. Emacs adds the function even when the feature is already loaded and keeps it after the feature loads: left there, a module turned off would keep an entry, and turned on again its new function would be dropped as `equal` to the old one, so its deferred work would never run |
| a new timer (`timer-list`, `timer-idle-list` compared before and after) | its function is a symbol defined under `drgnx-dir` (a layer timer is skipped: its run token owns it; anything else is *left*, below) | `cancel-timer`, if still pending |
| a global minor mode newly in `global-minor-modes` | it was off before | `(MODE -1)`, if still on; pushed after everything the setup pushed, so modes go off first and their own off code runs before the hook and timer undos. This is the one break in last in, first out: a mode goes off before undos the setup pushed after turning it on |
| a feature newly in `features` | always | none: kept for the report, `(drgnx-modules-features-of MODULE)` |

Labels read `hook HOOK FN`, `advice SYMBOL FN`, `list VAR ELEMENT`, `after-load FEATURE`, `timer FN`, `mode MODE`, cut to 100 characters. The undos make teardown and rollback complete for these doors.

The net's undos are unconditional: they check that the thing is still there, not whether another module still
needs it. So a change made by a claim-aware API — one whose undo hands over to another module's claim (the helpers
above) — must not also be recorded by the net: such an API makes its change inside `drgnx-modules--quietly`, which
binds `drgnx-module--in-helper` (the three advices record nothing) and marks the timers and global modes started
in its extent as seen, for nobody. Then a mode that module A's option turned on stays on while module B's claim on
the option stands. A plain `drgnx-modules-push-undo` next to a raw call (an unconditional undo too) may be
recorded twice; that is harmless, since the second finds nothing to do.

What it does **not** record:

- **Buffer-local changes**: `add-hook … nil t`, a buffer-local list value. Buffers own those.
- **`add-to-list` on `global-minor-modes` or `local-minor-modes`**: Emacs 31's `define-minor-mode` keeps them that
  way; the modes are compared after the setup instead.
- **A drgnx helper's own changes** (`drgnx-modules--quietly`, above).
- **Timers drgnx did not make are left, and listed.** The net cancels a timer only when its function is a symbol
  defined under `drgnx-dir`. Anything else — Emacs, an ELPA package, a user's module outside `drgnx-dir`, a lambda —
  may be a library's singleton, started lazily from code a setup calls (an edit starts undo's boundary timer, a buffer's
  jit-lock its context timer) and kept in a variable; cancelled, it would stay dead for the session (undo boundaries
  for process output would stop). Such a timer stays pending, and the module's report says so: `:left`, a list of
  `"timer FN (FILE)"` (FILE is where FN is defined, `no file` when it is not) or `"timer a lambda"`, newest first. It
  is cleared when the module's run starts and is in `drgnx-modules-report`. Read it as "this module's setup started
  these, and turning it off did not stop them": a line for a function that is the module's own means the module should
  start it through `drgnx-timer-start`, which ends it with the run.
- **Global modes are owned by the first module that turns them on.** "Newly on" is all the net sees: when module
  A turns `drgnx-signal-mode` on and B relies on it, tearing A down turns it off. Modes a module shares go through
  an option (`drgnx-module-set`, claim-aware) or B's `:teardown`/`requires`. And a mode a setup turns *off* is not
  turned back on at teardown.
- **Timer callbacks that fire inside a setup** (`sit-for`, `accept-process-output`) run with the module current,
  so what they change is recorded onto it.
- **The top level of a library the setup loads** (hooks, advice, list entries): it registers for itself and stays
  (`drgnx-modules--recording-p`). Timers and global modes are found by comparing lists, so one that a library
  starts at its top level while the setup loads it *is* recorded onto the setup — a library that does that is
  itself the bug.
- **`eval-after-load` forms that the setup's `require` triggers.** They run once, when their library loads, after
  `load-file-name` is back to the setup's. Recorded, turning the module off would undo them and turning it on
  again would not bring them back (the library is already loaded). So while they run (`do-after-load-evaluation`
  is advised too) no module is current, and the timers and modes they start are claimed by nobody. A form that
  names its owner records onto it.
- **A setup run inside another's** records onto its own module only: what an inner recorder found is claimed,
  and the outer one skips it.
- **`add-to-list` that the compiler rewrote.** Its compiler macro turns `(add-to-list 'VAR …)` into a plain
  `push` when VAR is not special at compile time — a lexical variable, or one whose `defvar` the compiling Emacs
  has not run, such as one defined in the caller's own file or declared with a bare `(defvar VAR)`
  (`drgnx-search.el`'s `drgnx-ai-retrievers`). Checked on 31.1. Use `drgnx-modules-push-undo` (or the
  module helpers) for such a list.
- `setq`, `setf`, `put`, `add-function`, key bindings, faces, frames: the module's own undo or `:teardown`.

**Deferred work: `drgnx-modules-with-owner`.** `(drgnx-modules-with-owner BODY…)` evaluates to a function: it
names the module whose setup evaluates the form, and when called later runs BODY as that module's code, with the
safety net — what BODY changes is recorded onto the module, as in its setup. Use it as the deferred thing itself:

```elisp
(eval-after-load 'drgnx-ai-ui (drgnx-modules-with-owner (add-to-list 'drgnx-ai-retrievers #'my-retriever t)))
```

A timer needs no wrapper: `(drgnx-timer-start 'my-key 1 #'my-fn :idle t)` in a setup is owned by that module run by
default, and its one-shot runs as the module's code, recorded the same way ([Timers](#timers), below).

Not `(with-eval-after-load 'x (drgnx-modules-with-owner …))`: there the form is evaluated only when `x` loads, so
it names no module, and its function is never called. Once the module is turned off, rolled back, or run again
(each run of a setup gets a fresh token in `drgnx-modules--runs`), the function does nothing and returns nil, so a
late `eval-after-load` or idle step of a turned-off module never runs and an off-on cycle never runs the old run's
work twice. Evaluated outside a setup, it just runs BODY. Each call installs the safety net for its extent (about
20 µs): for one-off work, not for a hook that runs on every command.

**Cost.** The safety net around a setup costs 16–22 µs (byte-compiled, measured with four doors: four `advice-add` and
`advice-remove`, two snapshots and their comparison), and up to about 70 µs in runs where the garbage it makes
brings a collection forward (65–73 µs measured so); 41 setups × 75 µs ≈ 3 ms at worst. The shipped startup stage (16 modules, batch) took 29.4 ms with
it and 28.2 ms without (5 runs each, within the runs' noise); the budget is 5 ms across all setups. The fifth door
(`eval-after-load`) adds one `advice-add` and `advice-remove` pair per setup, a few µs, not measured on its own.
`test/unit/modules-record-test.el` covers it, including `startup-is-unchanged`: the shipped modules' startup stage
gives the same statuses and commands with the recorder as without it.

### Writing a module that can be turned off

**Every module can be turned off.** A module's `:setup` changes global state only through recorded doors: drgnx's
`define` functions, `drgnx-module-hook` / `drgnx-module-advice` (named, paired with their removal) or `add-hook` /
`advice-add` of a named function, timers, `add-to-list` of a `defvar`ed variable (see "`add-to-list` that the
compiler rewrote" above), `eval-after-load`, global minor modes, `drgnx-module-set` for another
package's options, `drgnx-module-alist-put` for alist keys, `drgnx-module-face-spec` for face specs and
`drgnx-module-define-key` for remaps in global maps. An option, an alist key and a list element a setup sets this way
are the module's claims: they sit below Settings, Customize and the user's Lisp, and turning the module off drops
only its own (settings.md, "Module claims and the resolver"). Anything else — a theme, a connection, live frames'
parameters, a mode turned on in live buffers, a sub-module's own state — is undone by the module's `:teardown`
(which calls the sub-modules' off functions), or the module declares `:teardown 'restart`. A test never stubs a
setup to keep its effects out of the process: it sets the module up and tears it down. Code a setup defers
(`eval-after-load`, a timer callback) runs inside `drgnx-modules-with-owner`. Files under `modules/` register
nothing at top level. A new registry calls `drgnx-modules-push-undo` and has an undefine. Tests that set modules up
use `drgnx-test-with-modules` ([harness.md](harness.md)), and `bin/drgnx test --leaks` reports nothing for the
tests you add.

`test/unit/lint-teardown-test.el` checks it:

- `drgnx-teardown/every-module-leaves-nothing` sets each shipped module up alone with
  `(drgnx-test-with-modules (list M) :strict t)` and turns it off: the state after equals the state before, taken
  after the libraries its setup loads are loaded (features excepted, and the timers the recorder leaves alone;
  [harness.md](harness.md)). Every module is checked and the failures are reported together, each named with its
  module and what it left. Packages come from the
  user's ELPA when present (read-only, `DRGNX_USER_ELPA`), and no outside program is found, so none starts; a module
  whose packages are missing does not set up, and the test's message says which were not set up.
  `drgnx-teardown/off-on-off-is-off` turns each one off and on again in between: the second setup must set up the
  same things as the first, compared by what they are (a timer made again is a new object but the same timer) —
  no stacked timers, no idempotence guard that outlived the teardown. The timers the recorder leaves alone are left
  out here too (Glitnir's refresh, which each change of `child-frame-chrome` schedules once, is Nidhogg's).
  `restart` modules are not set up here: their own tests set them up `:strict`, and the helper unwinds their record
  (`core/basics`, `core/workbench`: `test/unit/mod-core-test.el`).
- `drgnx-lint/modules-register-nothing-at-load`: a registration (`add-hook`, `advice-add`, `add-to-list`,
  `with-eval-after-load`, a timer, a drgnx `define`…) that runs when a module file loads fails — it runs outside every setup, so nothing records it.
- `drgnx-lint/raw-global-forms-need-a-teardown`: in a module file, `with-eval-after-load` or an `eval-after-load`
  without `drgnx-modules-with-owner`, `setf (alist-get … VAR)` on a global variable, `face-spec-set`,
  `custom-set-*`, `setopt`, `setq-default`, `define-key global-map`, `default-frame-alist`,
  `modify-frame-parameters` and `add-function` on a global variable fail unless the module has a `:teardown`. Two fail whatever it has: a lambda on a global
  hook (name it) and `drgnx-modules-with-owner` directly inside `with-eval-after-load` (evaluated only when the
  feature loads, it names no module and never runs).

Modules not converted yet go on `drgnx-teardown--not-yet`, each with the migration batch that converts it; the
dynamic check and the raw-forms lint skip them, and the test's message counts them. Known top-level registrations
waiting for their batch go on `drgnx-teardown--load-registrations`; an entry whose registration is gone fails
too. Since the last batch (M12f: `ui/face`) both lists are empty: every shipped module is checked. A file under `modules/` that defines no module is listed in
`drgnx-teardown--library-files` with the module that uses it.

## Timers

### Keys and owners (`drgnx-timer.el`)

A timer that outlives the current command goes through one door:

```elisp
(drgnx-timer-start KEY SECS FN &key repeat idle args owner)   ; → KEY, or nil when OWNER is gone already
(drgnx-timer-start 'my-key 1 #'my-fn :idle t)                 ; in a setup: owned by that module run
(drgnx-timer-start (cons 'my-check buf) 30 #'my-check :repeat 30 :owner buf)
```

FN (with ARGS) runs after SECS, or after SECS of idleness with `:idle t`. `:repeat` is a number of seconds for a wall
timer and non-nil for an idle one (once per pause), as in `run-at-time` and `run-with-idle-timer`; a wall timer's
`:repeat t` signals `wrong-type-argument` on every Emacs (`run-at-time` refuses it). Then
`(drgnx-timer-cancel KEY)`, `(drgnx-timer-active-p KEY)` and `(drgnx-timer-cancel-owner OWNER)` (→ how many).

- **The key.** A second start of a KEY cancels its pending timer first, whatever started it: a setup run twice keeps
  one timer. KEY is a symbol named after its site (`hub-tick`, `persist-visit`), or `(SYMBOL . OBJECT)` for one timer
  per buffer, process or root, OBJECT a symbol, number, string, buffer, process, frame or window. Keys are compared
  with `equal`, so a struct or a list would hash by contents that change (a connection struct whose stderr grows):
  anything else signals `wrong-type-argument`. Key a timer by the process, never by its connection struct.
- **The function** is a symbol (`list-timers`, the fingerprint and the errors name it); a lambda, a closure or an
  `apply-partially` signals `wrong-type-argument`.
- **The owner.** nil (the default) is the module whose setup or `drgnx-modules-with-owner` code runs now, with its
  run token, else `:core`. A module symbol (`:owner 'tools/agents`, from a hook function that runs later) takes
  the module's current run; a module with no run refuses the start (nil, nothing started). A buffer owns its timers
  until it is killed: its first timer adds `drgnx-timer--buffer-killed` to the buffer's own `kill-buffer-hook`
  (permanent-local, as is its key list `drgnx-timer--buffer-keys`; no global hook). A process owns them while it
  lives; its sentinel (or the job runner) must call `(drgnx-timer-cancel-owner PROCESS)` when it dies, which also
  forgets the last runs of its `:min-interval` keys. `:core` lives as long as Emacs (the hub tick, the idle GC under
  the key `gc-idle`, the job stamp poll `(jobs-stamp . ID)`, the usage write `surfaces-usage`).
  Module repeats are keyed this way: `tools/agents` owns `agents-ui-mirror` (idle, every 30 s; its first look is the
  one-shot `agents-ui-mirror-first`, 3 s into the first pause) and `tools/jobs` owns
  `jobs-recount-idle` (idle, every 60 s), so a second setup replaces the timer instead of stacking another, and
  turning the module off ends it. Timers started later (from a command or a hook) name their module with `:owner`:
  `ui/face` owns quick help's `quickhelp-timeout`, `-unmap`, `-look`, `-away` and `-hover` and the start page's
  `start-first-frame`, `ui/terminal` the per-frame
  `(tty-fallback-hint . FRAME)`, `tools/jobs` the coalesced `jobs-recount`, `tools/ai` the `ai-probe` one-shot; the
  ghost-text pause is an idle debounce `(ai-ghost . BUFFER)` owned by the buffer, the Search view's typing pause
  and its pause after a listed file changed are debounces `(replace-pause . BUFFER)` and `(replace-refresh . BUFFER)`
  owned by the view's buffer (its rows are a view: below; the text search itself is the hub's). And an Ask's search limit
  `(ai-grep . PROCESS)` by the search process (its sentinel cancels it). With no run of the owner nothing starts.
  Core process timeouts are keyed by their process and owned by it, so the layer drops them when it dies: a check's
  limit `(agent-check-limit . PROC)` with its 3 s backstop and tree kill, the hung `systemctl` kill, a `claude` command's
  limit `(claude-cli-limit . PROC)`, the gateway's `(gateway-close . CONN)`, a sandboxed step's
  `(sandbox-step-timeout . PROC)`, worktree mode's git `(job-worktree-timeout . PROC)` (both cancelled by their
  sentinel) and, in a job proxy's own batch Emacs, each client's head deadline `(sandbox-proxy-head . CONN)` (a whole
  head cancels it). The change bus's one idle flush is `drgnx-timer-soon` `signal-flush` (`:core`): a burst of raw
  hooks arms it once, and a flush called directly cancels the pending one. It also delivers the state store's idle
  lane, so it goes when the last of `drgnx-signal-mode` and `drgnx-state-mode` turns off (a module's net skips
  `:core` timers). Three core timers have no process to own
  them and belong to `:core`: `ai-load-keys` (once per daemon, after `drgnx open`), `ai-first-window` (the idle look at
  the local AI runner) and a finished check's 0.1 s `(agent-check-finish . PROC)`, whose process is already dead. The status bar's debounced refresh is a fourth, `statusbar-refresh`, cancelled when the bar's mode turns off."

The Work space's views keep no timer of their own while hidden: a map tells the hub it is hidden and gets nothing
(`work/map/set {shown: false}`), the Board, the Timeline and the trail are hub-fed views the hub keeps current (they
keep no timer), the map's motion timers are owned by its buffer, and the module's `:teardown` kills the buffers.

The Explorer's three timers are owned by its buffer, so killing it ends them (and with no Explorer none starts):
`explorer-file-events` (`drgnx-timer-soon`, a wall timer `drgnx-explorer-event-delay` after a burst's first file event;
while a button is held or Find is on it waits again, so a redraw never lands under a press; on the rows path the hub
watches the folders itself, so a press pauses the view instead, `drgnx-explorer--rows-hold`, `explorer-held` (soon,
`drgnx-explorer-event-delay`): the hub's patches are kept, checked again each delay, and go in once the button counts
as released, a click first finding its row again by key), `explorer-git` (soon, 0.05 s
into a pause: the git status of every root, read once the tree is on screen) and `explorer-find` (Find's idle debounce,
0.1 s after typing pauses; the command cancels it when the minibuffer ends).

`core/drgnx-platform.el` (window-manager calls) owns its timers as `:core`: each belongs to one call that ends itself
(its answer, its error) and cancels the timer, so no module's end or process's death may drop one and leave the
callback uncalled. They are keyed per call: `(platform-call . PROCESS)` (the tool's time limit),
`(platform-watchdog . N)` (an adapter that never answers), `(wm-place-poll . N)` and `(wm-place-deadline . N)` (sway
and i3 placement), `(wm-hn-poll . N)` (Hyprland and niri placement), `(kwin-answer . N)` and `(kwin-place . N)`.

### What the fire wrapper guarantees

Every layer timer's Emacs function is `drgnx-timer--fire` with the entry as its argument. At each firing, in order:

1. A timer whose key now holds another entry (replaced or cancelled while it was ripe) does nothing.
2. An owner that is gone (a module turned off, rolled back or run again; a dead buffer or process) drops the entry:
   FN is never called for it. A buffer made with `inhibit-buffer-hooks` runs no `kill-buffer-hook`, so its timers
   go here, at their next firing.
3. A one-shot leaves the table before FN runs, so FN may start its key again. It takes its own Emacs timer with it
   (`drgnx-timer--drop`): an entry fired before its time, as the perf lab's settle does, leaves nothing pending
   (test `drgnx-timer-prim/an-entry-fired-early-cancels-its-own-timer`).
4. FN runs in `save-match-data`, with a buffer owner current. A one-shot `drgnx-timer-start` owned by a module runs
   as the module's code (`drgnx-modules--record-call`, as `drgnx-modules-with-owner` work does): what it changes is
   undone when the module is turned off. A repeating timer and every firing of the primitives (debounce, soon,
   poll, idle steps, their ON-TIMEOUT and ON-DONE) do not install the safety net, so they must not register hooks,
   advice or global modes.
5. Every error is caught: pushed on `drgnx-timer-errors` (newest first, at most 50 plists
   `(:key :owner :fn :error :failures :stopped :time)`) and posted as a `timers` `warn` event
   `timer KEY (FN) failed: MESSAGE` (a repeat only counts; a `message` only when the model cannot record it). A
   success resets the count. A timer that would run again (repeating, a poll, idle steps) stops at its
   `drgnx-timer-failure-limit`-th failure in a row (3): it is cancelled, its record says `:stopped t`, and
   `timers-report.eld` in the state dir (`drgnx-timer-report-file`; the hub writes `hub-timers-report.eld`) is
   rewritten, buffers and processes in it written as their printed names. The doctor's `timers` check lists what
   stopped in the last session. The debugger opens only with `debug-on-error` and a frame to show it: never in batch
   or a daemon with no client. Nothing on these paths prompts.

`(drgnx-timer-describe TIMER)` → `(:key K :owner O :kind KIND :fn FN)` for a layer timer (O without the run token),
else nil (`(drgnx-timer-fn TIMER)` is just the :fn, without building the list: the guards call it on every firing); `(drgnx-timer-pending)` → `(KEY OWNER KIND)` for every live key; `(drgnx-timer-reset)` cancels them all
(tests and the census). The layer never cancels a timer it did not make.

### The primitives: debounce, soon, poll, idle steps

Four calls cover the idioms a hand-written timer used to. Each takes a KEY, an `:owner` (default as in
`drgnx-timer-start`) and a named function, returns KEY (nil when the owner is gone already), and fires through
`drgnx-timer--fire`, so the owner check, the error record and the failure limit are the same.

```elisp
(drgnx-timer-debounce KEY SECS FN &key args idle owner)
(drgnx-timer-soon KEY SECS FN &key args idle min-interval owner)
(drgnx-timer-poll KEY INTERVAL FN &key deadline on-timeout args owner)
(drgnx-timer-idle-steps KEY SECS STEP &key args budget interruptible owner on-done)
```

| The old idiom | Use |
|---|---|
| cancel the timer and start it again on every event | `drgnx-timer-debounce` |
| `(unless (timerp X) (setq X (run-at-time …)))` | `drgnx-timer-soon` |
| a minimum interval between runs | `drgnx-timer-soon … :min-interval` |
| a lambda that looks "every N s" until something is true | `drgnx-timer-poll … :deadline` |
| "keep going while idle", a step at a time | `drgnx-timer-idle-steps` |
| `run-at-time 0 nil` out of a process filter or sentinel | stays raw |

- **Debounce.** FN runs with the last call's ARGS once SECS pass with no further call. While one is pending a call
  only stores ARGS and, for a wall debounce, the time (`drgnx-timer--now`): it makes no timer, does not look at the
  owner again and, for `:idle t`, reads no clock (an idle debounce arms one idle timer once; input resets idleness,
  so calls only store ARGS). A wall timer that fires earlier than SECS after the last call waits the remainder, in a
  new timer made from a delay. SECS and IDLE are those of the call that armed it. A call on a key that holds another
  kind of timer replaces it. The pending path costs 4 conses (the `&key` list) and one float per call under
  byte-compilation, no vector cell: `drgnx-timer-prim/debounce-while-pending-makes-no-timer` and
  `…/an-idle-debounce-reads-no-clock` assert it.
- **Soon.** FN runs once, SECS after the first call of a burst, with that call's ARGS; a call while pending does
  nothing and returns KEY. With `:min-interval` the delay is `max(SECS, LAST + MIN-INTERVAL - now)`, LAST being when
  the key's previous run began; a clock that stepped back never makes the wait longer than MIN-INTERVAL. LAST is
  in `drgnx-timer--last-run` (key → `(TIME . OWNER)`), kept only for keys that have a MIN-INTERVAL;
  `drgnx-timer-cancel`, `-cancel-owner` (a module's run end and a process owner's sentinel call it), `-reset` and
  the killing of the buffer that owns the key or is its OBJECT remove it. A key `(SYMBOL . FRAME)` or
  `(SYMBOL . WINDOW)` under a `:core` owner keeps its entry until one of those. `:idle t` with `:min-interval` mixes
  a wall-clock LAST with an idle delay: use it only if that is what you want. A live view uses it as its draw throttle (one key for the mark, another, plain `drgnx-timer-start`, for the
  continuation, so the interval never delays the next slice).
- **Poll.** `:deadline` is required: a positive number of seconds from the call, or the call signals
  `(wrong-type-argument numberp DEADLINE)` at once. Every INTERVAL FN runs with ARGS; non-nil ends the poll. At the
  first firing at or past the deadline ON-TIMEOUT runs with ARGS instead (once) and the poll ends. An owner that
  goes ends it with no ON-TIMEOUT; the failure limit ends it and calls ON-TIMEOUT once.
- **Idle steps.** For work that must finish soon after the user stops but never while they type. The *pause starter*
  is a repeating idle timer at SECS; after a firing that leaves work and saw no input, the *chain*, a one-shot idle
  timer SECS further into the same pause, carries on, so a pause long enough finishes all the steps. A firing calls
  STEP at least once, and again while it returns non-nil, no input is pending and BUDGET (default
  `drgnx-timer-step-budget`, 8 ms) is not spent. STEP returning nil cancels both timers, drops the key and runs
  ON-DONE. Input pending cancels the chain and the starter resumes SECS into the next pause (a stale chain is
  cancelled when the starter fires, so it never delays it). `:interruptible t` runs each step in `while-no-input`;
  an aborted step counts as input and runs again in the next pause (leave it off for steps that are unsafe to
  abort). A step that signals ends its firing with no chain; the failure limit stops the key with no ON-DONE
  (`drgnx-timer-errors` and the doctor's `timers` check show it). Drawing never uses idle steps.
- **A chain yields to input.** A timer that re-arms itself at 0 to carry on its work (a live view's slices, the
  Search's parse of a search's output) takes its delay from `(drgnx-timer-chain-delay)`: 0.0, or
  `drgnx-timer-chain-yield` (16 ms) while input is pending. Emacs's wait for input runs ripe timers back to back and
  leaves them only for keyboard input (`wait_reading_process_output` checks the keyboard buffer, not
  `unread-command-events`), so a chain at 0 starved input queued there (a key read again, the harness's typing)
  until the chain ended: the keys then ran in one burst with no redisplay between them. One link's wait lets the
  wait find no ripe timer and return, and the command loop reads the input first
  (`drgnx-timer-prim/a-chain-yields-to-pending-input`; the `replace-typing` workload, since removed, measured it).
  The same wait reads sockets and process output only once no timer is ripe, so a chain at 0 also held back an
  emacsclient, a search's output and agent streams until it ended. Links that run back to back for
  `drgnx-timer-chain-span` (100 ms) make the next one wait `drgnx-timer-chain-yield` too, and every chain's link
  waits until that yield ends (one chain cannot keep the wait busy while another yields). The run is the links
  fired one after another at the 0.0 the function returns (the float marks a chain's link: the entry firing now,
  `drgnx-timer--firing`, was armed with it); any other timer (a throttle, even one at the integer 0, or the yield's
  link) or a call from outside a timer begins a new one, so the pauses between runs never count (`drgnx-timer-prim/chains-running-back-to-back-yield-to-process-input`).

All four read the clock only through `drgnx-timer--now` and schedule by delays, so the clock fixture drives them:
`test/unit/core-timer-primitives-test.el` (`drgnx-timer-prim/`).

### The clock seams

The layer reads time and input only through `drgnx-timer--now` (`float-time`), `drgnx-timer--idle-time`
(`current-idle-time`) and `drgnx-timer--input-pending-p` (`input-pending-p`): plain functions, never `defsubst`, so
the clock fixture ([harness.md](harness.md#virtual-time)) overrides them and the layer follows virtual time. It
schedules by delays only (SECS is seconds from now, handed to `run-at-time` or `run-with-idle-timer` as is), never by
an absolute time computed from a clock read, which the fixture would shift twice. It reads `drgnx-timer--now` only
for differences (the debounce remainder, the throttle, the poll deadline, the step budget) and to stamp `:time` on an
error record.
`(drgnx-timer-now)` is the public clock for code outside the layer (notices, drawing). `drgnx-timer/the-clock-fixture-drives-the-seams`
checks the seams against the fixture; `test/unit/core-timer-test.el` covers the rest, all on the virtual clock.

### The rule and its lint

> A timer that outlives the current command goes through `drgnx-timer-*` with a key, an owner and a named function;
> debounce, coalesce, throttle, poll and idle work use the primitives. `run-at-time 0 nil` deferrals out of filters
> and sentinels may stay raw. A timer function that waits wraps the wait in `with-local-quit`.

`drgnx-lint/timers-go-through-the-layer` (`test/unit/lint-buffers-timers-test.el`) holds the rule in `core/` (except the layer
itself), `modules/` and `wb/`. It fails for a lambda, closure or `apply-partially` as the function of `run-at-time`, `run-with-timer`,
`run-with-idle-timer`, `timer-create`, `timer-set-function` or any `drgnx-timer-*` call, and for a raw
`run-at-time`, `run-with-timer`, `run-with-idle-timer`, `timer-set-time` or `timer-set-idle-time` unless its delay is
the literal `0` and its repeat is nil or absent (`(run-at-time 0 nil FN …)` passes, lambda or not). Sites that
predate the layer are counted per file in `drgnx-lint-timers--not-yet`; the lint compares each file's number of
violations with its count, so a new raw timer fails ("use `drgnx-timer-*`") and so does a migrated one that leaves
the count too high ("lower the count"). See [check.md](check.md#lints-on-the-source). The follow-path lint
(`drgnx-lint/no-timers-in-workbench-follow-paths`) counts a `drgnx-timer-start`, `-soon`, `-debounce` or `-poll`
form without `:idle t` as a timer start in `wb/`.

## Logical and device pixels (`drgnx-pixels.el`)

The look's sizes are logical pixels. On Nidhogg's native shells (Wayland and Naglfar, `drgnx-pixels-device-p`) a
frame's pixels are device pixels, so every size is turned into the frame's own pixels before it is drawn, through one
function and one rounding rule:

- `(drgnx-px LOGICAL &optional FRAME SCALE)` rounds half up: 26 is 33 at 1.25 and 35 at 4/3, 38 is 48 and 51. Emacs's
  `round` sends halves to the even number (26 → 32 but 38 → 48), which made neighbouring sizes move in opposite
  directions.
- `(drgnx-px-line WIDTH &optional FRAME SCALE)` is for lines: a thin line (1 logical pixel or less) is max(1,
  floor(scale)) pixels (1 at 1.25 and 4/3, 2 at 2, as the mockups' 1 CSS px at scale 2); a line under 2 is
  max(1, floor(WIDTH × scale)); a wider one is `drgnx-px`.
- `(drgnx-pixels-cached KEY FRAME FN)` is how the chrome (the rail, the title row, the tab lines, the composer) keeps
  a size it works out: FN is called with FRAME once for each scale seen under KEY, so frames of one scale share it and a
  frame on another monitor sizes itself at its own. `(drgnx-pixels-cache-reset)` empties it; a UI scale change does.
- `(drgnx-pixels-scale &optional FRAME)` is the factor both use: the display scale on a native shell (1.0 elsewhere)
  times the UI scale, `(drgnx-pixels-ui-scale FRAME)`: the root frame's, which ui/look's `drgnx-look-scale` sets on
  every graphical root frame with `(drgnx-pixels-set-ui-scale FRAME SCALE)` (1.0 without one). It is kept in a
  frame-weak table, not a frame parameter: `frame-parameter` copies the frame's whole parameter list to read a
  parameter of drgnx's own, and the scale is read on every bar build and row. Reading it conses nothing, a budget
  `drgnx-pixels/the-scale-conses-nothing` holds.
- A size made of parts adds the rounded parts (`(+ (drgnx-px 26) (drgnx-px 6))`), never `drgnx-px` of the sum, so a
  row and its gap add up to what is drawn.
- A face's `:box` line widths are the exception: Nidhogg's shells take them in logical pixels and draw them at the
  display scale themselves (as NS takes points), so a width made in frame pixels doubles at scale 2 if given as it is.
  Every computed `:box` width goes through `(drgnx-pixels-box-width PX &optional FRAME)`, which divides by the scale
  there (half up, at least 1, sign kept) and returns PX elsewhere. A box that makes up an exact height (the status
  bar's row, the palette's footer) takes `(drgnx-pixels-box-fit PX FRAME)`, the widest width the scale draws that is
  at most PX (at 2 a 15 px pad is drawn as 14), and fills the pixels left over with a spacer of the row's whole height (a box adds to the text's height, not to a
  spacer's). Corner radii are not scaled by Nidhogg: they stay `drgnx-px`. Theme
  literals (`:line-width 1`) are logical already. `test/ui/look-box-widths-gui-test.el` reads the drawn widths.
- A frame's `internal-border-width` and `child-frame-border-width` are the same: Nidhogg's shells take them in logical
  pixels and draw them at the display scale (a third-party child frame, such as posframe's `:border-width 2`, draws
  4 device px at 2). A width made in frame pixels (`drgnx-px`, `drgnx-px-line`: the palette's ring, a toast's pad, the
  cards' edge) is given through `(drgnx-pixels-border-width PX &optional FRAME)` (`drgnx-pixels-box-width`'s
  conversion); a literal (`(child-frame-border-width . 1)`) is logical already. The parameter gives back what was
  set: code that sizes a frame by its border reads the drawn width, `frame-internal-border-width` (a child frame's
  ring when it has one) or `frame-child-frame-border-width`. `test/ui/frame-borders-gui-test.el` reads them.
- An image already sized in device pixels (the hub's row images, `drgnx-view-patch--image`) is made with `:scale 1`;
  without it Emacs applies `image-scaling-factor`, a guess from the font (1.6 at scale 2), on top.

Never multiply by `frame-scale-factor` yourself, and never test `(featurep 'nidhogg-wayland)` for it: a Naglfar
frame counts device pixels too. Tests pass SCALE to check the four scales (1, 1.25, 4/3, 2) without a display
(`test/unit/look-pixels-test.el`).

## The window margins (`drgnx-margins.el`)

Nothing sets a window's margins directly. Owners make **claims** on a buffer:
`(drgnx-margins-claim OWNER COLUMNS :side 'left :order N)`, where nil or 0 takes the claim back. Zen sets a
**centring** per window: `(drgnx-margins-centre WINDOW COLUMNS)`. A window's margin on a side is its centring plus
the sum of its buffer's claims there. It is set again on every claim or centring, when a window shows another
buffer, and when a window's size changes. The window hooks are on only while some claim or centring exists. Claims
sit side by side, lowest order outermost. On the left in terminals that is the debug column (0), the agents' strip
(1), then the change marks (2). On the right, a terminal window with the scroll bar adds one column of its own after
the claims (`drgnx-margins-ruler WINDOW ON`, a window parameter: the scroll bar is per window, not per buffer).
A margin or fringe narrows the window's body, and `window-preserve-size` is of the body: the margins and the scroll bar's
fringe go through `drgnx-margins-keep-preserved-size`, which moves the preserved width by what the change took, so a dock
the grid sized keeps its size (the sidebar shrank when another dock opened beside it).

An owner starts each margin string with `(drgnx-margins-pad OWNER)`: blanks up to its claim, computed for the
buffer's first window. `drgnx-margins-changed-functions` runs with the buffer when places may have moved. Tests:
`test/unit/margins-test.el`.

## The scroll bar and its marks (`drgnx-ruler.el`)

Every scrollable surface's scroll bar: a strip at the window's right edge with a thumb over the part shown and the
file's marks, the whole content top to bottom (the minimap design's state A, `minimap-folding.html`; the user guide is
[minimap.md](../guide/minimap.md)). Nidhogg draws it: Glitnir's overview ruler, the window parameter `glitnir-ruler`
(Nidhogg's case `2026-11-13-glitnir-overview-ruler-case`). The strip, its marks and the thumb are block bars that C
lists at each publish.

- **Where.** `drgnx-scrollbar-mode` (global; module `editor/minimap`, setting `drgnx-minimap-ruler`) gives every
  window `drgnx-scrollbar-window-p` names the strip: editor groups, the docked panes (`drgnx-role` `dock`, `panel`,
  `right`), popup lanes and child frames' windows. Never the minibuffer, chrome (the status bar and other roles), a
  package's side window, or a window with the parameter `drgnx-minimap-exclude` or on a frame with it (Nidhogg's
  menus, `drgnx-menu-look.el`: sized to their rows, a strip would narrow them).
- **Hidden while it fits.** With `drgnx-minimap-hide-short` the spec carries `:hide-short`, and C draws nothing while
  the window's first row starts the text and a row reaches its end (a window fitted to its lines, the agent panel's
  header, has no row for the final newline's empty line). The fringe keeps the strip's width, so nothing reflows
  when the content grows past the window.
- **Views the hub sends a window of.** A buffer that holds rows FROM to FROM + LENGTH of a view of TOTAL rows names
  them through `drgnx-ruler-span-function` (Sjá's buffers: `drgnx-view-sja-ruler-span`, the window of
  `drgnx-view-sja-window-list`). The spec's `:span` makes the strip stand for the TOTAL rows. The Sjá draw calls
  `drgnx-ruler-update`, which sets the parameter only when the span moved. A press outside the rows held goes to
  `drgnx-ruler-goto-fraction-function`, which asks the hub for the window around that row (`view/window`) and goes
  there after the draw.
- **The horizontal strip** (`glitnir-hstrip`, design 2026-11-18 §3.1). `drgnx-minimap--place` gives it to the windows
  `drgnx-minimap-hstrip-window-p` names: editors (no `drgnx-role`, not a popup or a child frame's, a file's or a text
  buffer that is not a view or a special mode), and any surface whose buffer sets `drgnx-hscrollbar`. The spec is in
  device px: `:height` 12, `:lane` 8 (the hit height, the strip's bottom), `:thumb-inset`, `:radius`, `:least` (the
  thumb's least length) and `:band`, the vertical thumb's face and opacity. C decides when it shows (the window cuts
  its lines and a line is wider than the text). A press or drag reaches Lisp as the special event
  `(glitnir-hstrip WINDOW HSCROLL)`, one per frame, HSCROLL in WINDOW's columns; `drgnx-minimap-hstrip-scroll` calls
  `set-window-hscroll` and leaves point and the selected window alone. The sideways wheel, tilt and Shift-wheel go
  to `drgnx-hscroll-wheel`, which does nothing over a window that wraps its lines and else calls `mwheel-scroll`;
  the module turns `mouse-wheel-tilt-scroll` on.
- **Producers.** One owner draws; producers hand it marks. A producer calls `(drgnx-ruler-source OWNER FUNCTION)` in a
  buffer. FUNCTION returns `(POS LANE FACE PRIORITY [SHAPE END])` marks, LANE `left`, `middle`, `right` or `full`,
  SHAPE nil or `dot` (6 px round, a breakpoint), END a position the mark runs down to (a run of changed lines).
  - nil for FUNCTION takes OWNER's marks away. With no producer left, `drgnx-ruler-mode` goes off; the strip stays
    while the scroll bar is on.
  - The ruler asks again on `drgnx-ruler-refresh` (a producer's marks changed) and, debounced 0.3 s, after an edit.
  - A higher PRIORITY is drawn on top.
  - Producers (`core/drgnx-marks.el`): the change bars (left lane, one mark per run of lines), Flymake
    (right lane, set once per report after 100 ms), isearch hits (middle lane, the whole buffer once per search
    string), the Problems list's error and warning rows, bookmarks in the file (a variable watcher on
    `bookmark-alist`, debounced), the symbol at point's uses (`drgnx-marks-symbol-uses`, a 400 ms idle timer), agent
    edits (the edit history's `drgnx-history-drained-functions`, origin `agent:…`, kept as at most
    `drgnx-marks-agent-max` marker pairs); the debug column (breakpoints as `dot`s, the stopped line).
- **Kinds and the line model.** Each mark has a kind (`drgnx-ruler-kinds`; its index is the line model's number):
  its face's (`drgnx-ruler-face-kinds`, a problem's severity), else its producer's (`drgnx-ruler-owner-kinds`), else
  `other`. `drgnx-marks-kinds` filters them. On Nidhogg, `drgnx-ruler--sync` gives the buffer text's line model
  (`nidhogg-lines-set-marks`, Nidhogg's Hlidskjalf) each kind's marks as `[POS END LANE CLASS PRIORITY]` vectors, only
  the kinds whose set changed; after an edit (the model has moved them) every kind once more. The model shifts them on
  every edit, and the strip then measures visible lines.
- **Next and previous.** `drgnx-marks-step KINDS DIR` goes to the next mark after the current line (or the previous
  before it), wrapping, and says `drgnx-marks-announcement`: "KIND N of M[: MESSAGE], line L" (a problem's message
  is Flymake's first line). The line model answers (`nidhogg-lines-next-mark`, `nidhogg-lines-counts`); without it,
  the marks as last asked. Commands (module `editor/minimap`): `mark-next`/`-previous`, `change-next`/`-previous`,
  `bookmark-next`/`-previous`, `agent-edit-next`/`-previous`; `code-next-problem`/`-previous` (module `lang`) go
  through `drgnx-marks-next-problem`, which falls back to Flymake's own when the buffer has no problem marks.
- **Bookmarks.** `bookmark-toggle`, `bookmark-name` and `bookmark-go` (`drgnx-marks-bookmark-*`) keep bookmark.el's
  records: a line's bookmark is `bookmark-make-record-default` at the line's start with the handler `drgnx-bookmark`
  (bookmark.el's default handler), stored with `bookmark-store`, so bookmark.el's file, `C-x r b` and its list keep
  working; Go lists this file's bookmarks first, by line. The watch on `bookmark-alist` marks them.
- **The hub's layers.** What the hub knows of a file that the line model does not (labels, fold ranges for buffers no
  parser folds, heat, a huge file's density buckets) goes to Nidhogg's Sjá as a `view-model` line whose data holds
  `minimap` (`view::minimap::line` in Ratatoskr: file, layer `labels`, `folds`, `heat:SOURCE` or `density`, version,
  items; null items remove the layer). The framed reader hands it to Sjá whole, so no Lisp string is made of it; Sjá
  keeps the newest version of each layer by file, and the line model and the minimap layer read it there
  (`nidhogg-view-minimap` from Lisp). The fixture `tests/fixtures/minimap-push.json` is the hub's lines, and Sjá's
  test loads the same file.
- **The minimap.** `editor/minimap` hooks `drgnx-ruler-place-functions` (run with each window and whether it shows
  the strip, when its strip is placed: no Lisp per scroll). An editor window (`drgnx-minimap-window-p`: the strip
  shown, `drgnx-minimap` on, a file or a `prog-mode`/`text-mode`/`diff-mode` buffer that is neither a Sjá view nor a special mode)
  gets the window parameter `glitnir-minimap`: `:width` (`drgnx-minimap-width`, 80–200), `:scale` (`drgnx-minimap-scale`,
  1–3), `:left` (`drgnx-minimap-side`), `:open` while sticky (`drgnx-minimap-sticky`), the colours, `:nesting`,
  and with `drgnx-minimap-labels` the labels' `:labels` (`t` or `marks-only`), their colours (`:label`, `:sub` for a
  nested definition, `:accent` for the one under the pointer, `:mark` for a MARK section), `:label-face` (the font)
  and `:file`, the file's true name, which keys the hub's `labels` layer in Sjá. The buffer's line model gets the MARK
  expression (`nidhogg-lines-set-section-regexp`, `drgnx-minimap-mark-regexp`, Rust regex syntax) and finds the MARK
  sections itself; the hub is told the file is shown (`minimap/watch`, once per change of file) and sends the
  definitions. Nidhogg draws the rest (Glitnir's minimap layer: tiles, labels, the pointer). A buffer with pinned
  regions (`editor/sticky`'s `drgnx-pin-region`) adds `:pin-kind` (the line model's `pin` kind, `drgnx-ruler-kinds`),
  `:pin` (the face `drgnx-marks-pin`) and `:pin-names` (a vector, buffer order): the bands are the scroll bar's `pin`
  marks (owner `pins`, each with its END), which the line model moves with edits, so the spec never carries positions.
  With a heat layer (`drgnx-minimap-layer`, design X3) the spec adds `:heat` (the layer's name: Sjá's `heat:NAME` of
  `:file`, which is then sent with labels off too) and the ramp's ends `:heat-low` (`drgnx-border-strong`) and
  `:heat-high` (`drgnx-agent-2`); the watch asks the hub for that layer (`minimap/watch`'s `heat`, with `coverage`,
  the places of `drgnx-minimap-coverage-files`, or `profile`, `drgnx-minimap-profile-file`), again when the layer or
  its inputs change. A diff buffer (no file needed: `diff-mode` gets the minimap) or a file with `drgnx-hunks-mode`
  adds `:hunk-labels`, a vector of `[LINE TEXT]` (lines from 1, `hunk N · +A −R`), and `:hunk` (`drgnx-text-muted`):
  `drgnx-marks-hunks` counts a diff buffer's @@ hunks once per text change and reads a file's from `drgnx-hunks--data`;
  the lines are not moved by C, the next placement (the ruler's debounced refresh after an edit, or the change marks'
  redraw) sends them again. `drgnx-marks-next-change` goes by those hunks there (`drgnx-marks-step-hunk`).
- **Peek, problems card, trail, describe** (`modules/editor/drgnx-minimap-peek.el`, design M2, X8, M4, A2). Nidhogg
  sends one `glitnir-minimap` event per rest of the pointer (`glitnir-minimap-functions`: `dwell` on a row,
  `dwell-marks` on the marks lane, `dwell-label` on a label); `drgnx-minimap--event` is the one hover-time Lisp call.
  The peek and the problems card share one child frame (`drgnx-minimap--card`, marked `drgnx-minimap-exclude`): the
  peek shows the editor's own buffer from the row's lines, the card a buffer of Flymake's diagnostics in the section
  (`drgnx-minimap--section`: the innermost fold range holding the row, else its MARK section, else the buffer). Its
  keys are a transient map (RET, a click, Esc; any other key closes it and runs); a 150 ms poll of the pointer runs
  only while it shows. The trail: the line model keeps the visits (`nidhogg-lines-trail-note`), noted by an idle timer
  (`drgnx-minimap-trail-dwell`) and on jumps (`xref-after-jump-hook`, `drgnx-marks-jump-functions` that
  `drgnx-marks-step` runs, the cards' jumps), which also flash the row (`glitnir-minimap-flash`); the spec's `:trail`
  and `:trail-length` draw it. `minimap-describe` speaks `drgnx-minimap-description`. A card can carry its own keys
  (`drgnx-minimap--show-card`'s MAP; its commands join `drgnx-minimap--card-commands`).
- **Density strip** (`modules/editor/drgnx-minimap-density.el`, design M7, §7.6). `drgnx-minimap-density-p` (a
  large file, or more lines than `drgnx-minimap-density-above`, counted only when the buffer has more characters than
  that, memoized on the modification tick) makes `drgnx-minimap--place` skip the line model and set a `:density` spec
  (with `:chunk` (START . FILE-BYTES) for a vlf chunk, followed on `vlf-after-batch-functions`); the watch carries
  `:density` with `drgnx-minimap-density-regexps`. The hub scans the file on disk (`view/minimap/density.rs`) and
  sends Sjá the `density` layer in parts. `dwell-bucket` asks `minimap/bucket` for the bucket's first lines and shows
  them in the card (KIND `bucket`, its own keys); its jump maps the byte through the chunk's start.
- **Search, focus, line selection, Outline sync** (`modules/editor/drgnx-minimap-search.el`, design X1, X2, X7).
  isearch's hits come from the line model's scan (`nidhogg-lines-search`, then `nidhogg-lines-search-step` in 4 ms
  idle slices through `drgnx-timer-idle-steps`, key `marks-search-scan`; `core/drgnx-marks.el`): the model's hits
  become the `search` marks, `nidhogg-lines-search-current` follows isearch, and the spec's `:hit` draws them. A
  query the model cannot read (`nidhogg-lines-search` nil, or a `fallback` step) is scanned by Lisp, which skips
  empty matches as `how-many` does, so both count the same. `minimap-focus` puts `:open t` in the window's spec and
  a transient map on the keys; leaving puts point and the window start back. A Shift-drag sends `select-start`,
  `select-extend` and `select-end`; the lines between are selected whole and the end shows the chip (a card of
  KIND `chip`). `label-hover` (once per change) lights the Outline's row locally: Sjá's `at-line` names it,
  `drgnx-view-row-start` places an overlay; the hub is not asked. The Outline sends the folded ranges' first lines
  (`drgnx-fold-folded-lines`) with `outline/set` and again on `drgnx-fold-changed-hook`.
- **Sticky lines.** `editor/sticky` with `drgnx-sticky-style` `lines` draws the scope start lines in a pooled child
  frame per window over its top rows (`drgnx-sticky--cards`), its window and frame marked `drgnx-minimap-exclude`. The
  header's memo `sticky-segment` (once per window start, text change above it, or hub answer) works out the scopes
  from `drgnx-fold-ranges` (else tree-sitter) and asks for a refill (a 0 s debounce: no frame change inside a
  redisplay) only when the set differs from the card's; a scroll inside the same scopes runs nothing.
  The store's `pane-resized` and `windows-changed` events (a `now` subscription that arms a 0 s timer) move the cards
  with their windows. `drgnx-pin-show` fills the same card with a pin's
  lines and keeps it there until toggled off.
  - **Columns** (design 2026-11-18 §3.4e). The card takes the editor's font (frame parameter) and its buffer's
    `face-remapping-alist` (text-scale). Numbers, only when the editor shows them, sit in the card's left margin
    (a `(margin left-margin)` display string), padded to the editor's `line-number-display-width`, not to the card's
    last line. The margin is whole columns, so `drgnx-sticky--margin` sizes it to the string's pixel width rounded up
    and moves the card left by the remainder (`drgnx-sticky--shift`). The text then starts at the editor's text column,
    and the margin does not scroll sideways. The card's window carries `nidhogg-hscroll-of` WINDOW, from which
    Nidhogg copies the editor's hscroll in pixels.
- **Folding.** `editor/fold` (`modules/editor/drgnx-fold.el`) reads the line model's one fold table (`nidhogg-lines-folds`,
  `nidhogg-lines-fold-at`: `(BEG END KIND DEPTH SOURCE)`, BEG the first line's start, END the last line's end). Its
  sources are numbers: 0 tree-sitter, 1 the hub, 2 headings and 4 indentation (the model finds those itself, again
  after each change: `nidhogg-lines-set-fold-sources`), 3 notebook cells and 5 manual folds (sent by the module,
  `nidhogg-lines-set-folds`). Kinds: 0 block, 1 function, 2 class, 3 comment, 4 import, 5 test, 6 region, 7 cell,
  8 heading (`drgnx-fold-kinds`). A fold is an overlay (`drgnx-fold` t, `invisible`, `display` the summary,
  `isearch-open-invisible`) from the first line's end to END; after each command the overlays' ranges go to the model
  (`nidhogg-lines-set-hidden`, each `(BEG END NAME)`: a named fold's name is the minimap's pill), which leaves their
  lines out of the scroll bar and the minimap. Org folds with `org-fold`; `evil-fold-list` gets a provider for
  `drgnx-fold-mode`. The fold arrows are Nidhogg's (`glitnir-fold-arrows`, drawn from the fold table at publish): the
  module sets the window parameter on editor windows of graphical frames from `drgnx-ruler-place-functions`
  (`drgnx-fold--place-arrows`, `drgnx-fold-arrows`), and a click arrives as `[left-fringe mouse-1]` in
  `drgnx-fold-mode-map` (`drgnx-fold-fringe-click`: only on a line that starts a range). While arrows show, the left
  fringe's own part is the gutter `drgnx-fold--gutter` (5 + 18 logical px, minimap-folding.html's `.g` and `.fa`;
  `drgnx-fold--set-gutter`, its width before kept in `drgnx-fold-fringe`); with a scroll bar on the left that own
  part is the ruler's `drgnx-ruler-fringe`, so the ruler keeps it. The chevron is 12 px, centred in the 18 px column;
  Nidhogg counts its `:inset` from the fringe's inner edge, so a left strip adds its width.
- **The strip.** 12 logical px wide in the window's right fringe, beside the text. Lanes left 1–4, middle 4–8, right
  8–11, full 0–12; marks 2 px tall, radius 1; the thumb inset 3 px each side, radius 3, `drgnx-ruler-view`'s foreground
  at 26 %; all through `drgnx-px`. The themes give that face the text colour (`fg`, the look's `--fg`), never a fill
  token: 26 % of a fill such as `hover` sits a step from every surface and the thumb vanishes.
  - The fringe is widened by the strip with `set-window-fringes` only when the strip comes or goes, or the scale
    changes (`drgnx-scrollbar-refresh-all` on the density hook). Its own width is kept in the window parameter
    `drgnx-ruler-fringe`, which is also the strip's `:right`; `drgnx-ruler-side` says which fringe that is. With
    `drgnx-ruler-left-function` (the minimap's side, `drgnx-minimap--ruler-left-p` for editors when
    `drgnx-minimap-side` is `left`) the strip is in the left fringe beside the text (`:left`), the fringe's own part
    outermost, where the fold arrows keep to (their `:inset` skips the strip). On a terminal the strip's column is
    `drgnx-margins-ruler`'s: the right margin's last column, or with `left` the left margin's first, before every left
    claim (`drgnx-margins-offset` counts it).
  - The fringe's own pixels stay outermost, so `drgnx-look-edge-drag` keeps its hit area: a press there goes to it
    (`drgnx-ruler-press`).
  - A window that shows another buffer gets that buffer's strip (`window-buffer-change-functions`). The ruler mode
    turns off before a new major mode or a kill drops its locals.
- **Marks and thumb.** Marks sit at their position's fraction of the buffer (of the view with a span), by characters,
  as Emacs's scroll bar measures. The thumb is computed by C from the window's start and end. So a scroll runs no Lisp.
- **When it is set.** `glitnir-ruler` is set only when its value changes. Glitnir resolves the faces again on a theme
  change.
- **Mouse.** A press on the strip (`<right-fringe> <down-mouse-1>`, `drgnx-ruler-press`) goes to the place under the
  pointer, centred, and a drag follows the pointer until the button comes up: one `recenter` per motion, the one
  place Lisp runs per pointer move. `drgnx-ruler-click` serves buffers whose marks show without the scroll bar.
- **Where there is none.** No strip without Nidhogg's feature `glitnir-ruler` (`drgnx-ruler-available-p`).
- **Sticky.** While `drgnx-minimap-sticky` is on and the side is `right`, `drgnx-minimap--reserve` calls
  `drgnx-ruler-reserve WINDOW PX`: the right fringe grows by the minimap's width inside the strip (the strip stays
  outermost, its `:right` unchanged), so the text narrows and Glitnir's minimap, which opens leftwards from the strip,
  covers fringe, not code (design §3, "Sticky-open"). The settings' `:apply` places every window again. Glitnir draws
  the ruler on the right only, so `left` moves the minimap, not the strip, and a sticky left minimap covers text.
- **Announcements (design A2).** Fold says `folded 38 lines, 2 errors` (`drgnx-fold--announce`: the lines hidden,
  then errors and warnings when there are any, counted by `drgnx-marks--count`); the next-mark keys say
  `error 2 of 7: …, line 1,606` (`drgnx-marks-announcement`); `minimap-describe` the section at point.
- **Terminals (design §7.8, stage T).** A terminal window gets no fringe: `drgnx-ruler--show` gives it a one-column
  right margin instead (`drgnx-margins-ruler`, outermost, so it is the margin's last column) and the same spec.
  Nidhogg's C fills that column in the frame's desired matrix (`┃` thumb, `│` rail, `▐` marks), so `update_frame`
  owns the cells and a scroll runs no Lisp. Checked by `test/tty/minimap-tty-test.el` (a counter on the placing).
- **Checks.** `ruler-test.el` and `marks-test.el` (batch); the look scenes check every scrollable window of every
  scene (`drgnx-look-scene-scrollbars`: the strip is set, and on the root frame drawn exactly when the content runs
  past the window, from two snapshots of the root frame with and without the strips (the checker marks each window
  it toggles with `force-window-update`, so the root is redrawn while a popup has the focus); a child frame's own strips are
  not judged for drawing; a strip under the palette's child frame, a tile switcher's card or a popup the scene opens on purpose, its
  `:covers` in `drgnx-look-scenes`, is not judged, one under any other child frame, a toast say, is an error);
  Nidhogg's `glitnir-gui/the-ruler-*` rows check the pixels.
- **Perf.** `debug-ruler-scroll` (10,000 lines, 200 marks) against `debug-ruler-baseline`, the same scroll with the
  ruler off (docs/develop/perf.md, "The overview ruler"). The margin version this
  replaced cost 0.4–1.1 ms a page, all of it in the margin's glyphs.

## Epochs, memos and caches (`drgnx-memo.el`)

Code that runs on redisplay or per keystroke only reads what is cached. Three tools keep the cache honest and
cheap. The library needs nothing but Emacs (the recorder is reached through `fboundp`), so batch processes load it.

| Use | When | Cost of a read |
| --- | --- | --- |
| **Epoch** | Something several results depend on changes now and then, and a hook or a variable set tells you when. | 0 allocation |
| **Memo** | One result per window, buffer, frame or (no object) per session, rebuilt only when its inputs changed. | a hit allocates 0 |
| **Cache** | Many results by key: per buffer, window, frame or process, or by string, kept within a cap. | a string hit stamps with `setcdr`, 0 |

### Epochs

`(drgnx-epoch-define NAME &key per redisplay watch doc)` declares a counter. `per` is nil (one global counter),
`buffer` (a base plus one count per buffer, weak on the buffer) or `object` (an `equal` table of counts: one fixnum per
distinct object for as long as the epoch is defined, so key it by ids; it is never weak on the key, because a collected
key would take its count back to 0 and a memo could see a value again). `(drgnx-epoch NAME
&optional OBJECT)` is a fixnum: for a per epoch the base plus the object's own count, so either bump moves it;
without OBJECT, a `buffer` epoch gives its base and an `object` epoch the total of every bump. Counters wrap at the
fixnum limit. `(drgnx-epoch-bump NAME &optional OBJECT)` returns the new value; with `:redisplay t` it also calls
`force-mode-line-update` (every window for a global, base or object bump, that buffer's for a buffer's).

`drgnx-epoch` is a macro. A quoted literal NAME that is not defined signals `No epoch NAME` when the form is
expanded, so a typo fails the build; define the epoch above its first use in the file (`drgnx-epoch-define` with a
literal name is noted at expansion), or `require` the file that does. A computed NAME is checked at run time.

`:watch VARIABLES` (or `(drgnx-epoch-watch NAME VARIABLES)`) declares the variables whose setting bumps NAME;
nothing is watched until a module activates the epoch (below). The watcher `drgnx-memo--watcher`
(`add-variable-watcher`) reacts to `set`, `makunbound` and `defvaralias`, never to a reported `let` or `unlet`.
Emacs does not report every binding as a `let`, so the watcher also skips a `set` of an atom `eq` to the value
it replaces (a cons is never skipped: an in-place edit keeps its head). What that means for a per-buffer variable
such as `tab-width`, `indent-tabs-mode` or `buffer-file-coding-system`:

- already local in the buffer: `let` and `unlet` are reported as such and ignored;
- not local in the buffer: a `let` binds the *default*, and Emacs reports the binding and the unbinding as a
  `set` with no buffer. Bound to the value it already has, nothing moves. Bound to a *different* value, each of the two
  reports is a global `set`: it bumps the base and moves every buffer's epoch, twice per `let`. A consumer's watched
  list must not include a per-buffer variable that other code often rebinds to other values. The status bar's
  `buffer-look` watches `tab-width`, `indent-tabs-mode` and `buffer-file-coding-system`: Emacs's own Lisp binds
  `indent-tabs-mode` to nil in a handful of commands (Dired, Org, picture, texinfo, chart), none on a per-keystroke
  path, and so do drgnx's config writer and formatter (`(let ((indent-tabs-mode nil)) …)`), so such a rebind rebuilds
  every bar once (pinned by `drgnx-statusbar/a-let-of-tab-width-to-another-value-rebuilds-every-bar`; a `let` to the
  same value or of a local variable rebuilds nothing);
- a buffer-local set bumps that buffer's own count (the watcher's WHERE); a global set (`setq-default`) bumps the base.

`drgnx-memo--watched` maps each variable that is watched now to its epochs.

**What is watched is a closed list**, each entry tested. A watcher costs about 0.2 µs per set (a `setq` of an unwatched
variable 0.011 µs; an empty watcher costs 0.066 µs), so it goes on variables that change rarely. **Hot values stay plain
`eq` memo keys and are never watched**: point, `buffer-chars-modified-tick`, `default-directory`, `mode-line-process`,
keycast's keys, the window's start and width. The memo compares them for free.

### Memos

```elisp
(drgnx-memo-define window-badge :on window
  :keys ((window-point object) (buffer-chars-modified-tick) (drgnx-epoch 'git)))
(drgnx-memo window-badge (selected-window) (build-the-badge))
```

`drgnx-memo-define` (a macro, `eval-and-compile`: a declaration at the top level of a file) takes an unquoted NAME and
`:on` `window`, `buffer`, `frame` or nil (one global slot). The key forms are evaluated where `drgnx-memo` is used;
they may refer to `object`. The table is weak on the object. `(drgnx-memo NAME OBJECT BUILD)` evaluates each key form
once. When every value is `eq` to the stored one it returns the stored value and conses nothing; otherwise it runs
BUILD, writes the values into the object's vector with `aset` (made on the first miss) and returns BUILD's value.
Keys compare with `eq`: use fixnums, symbols, objects and epochs, not fresh strings, lists or floats (those never
hit). `(drgnx-memo-forget NAME &optional OBJECT)` drops one object's value, or all.

### Memo clients

What redisplay reads, built once per change (PERF-L L6):

| Memo | On | Rebuilt when | Epoch |
| --- | --- | --- | --- |
| `sticky-segment` (`drgnx-sticky.el`) | window | the window's start moves, it shows another buffer, or the epoch `sticky` of its buffer moves | `sticky` (per buffer), bumped by an edit at or above the start of a window showing the buffer, by the hub's answer for its scopes and once its tree-sitter parse lands |
| `live-header` (`drgnx-live.el`) | buffer | the epoch `live-tabs` of the view moves | `live-tabs` (per buffer), bumped where the tabs, the watched tab or driving change (`drgnx-live--tabs-changed`) |
| `statusbar-bar` (`drgnx-statusbar.el`) | window | one of six epochs moves, or a plain value: the position the bar shows (not point: the text of `statusbar-position`, nil for a bar with no position), the change tick, the narrowing, width, full or compact, the selection, the buffer, `default-directory`, `mode-line-process`, a macro being recorded, keycast's keys, which-function's name, the text of other packages' entries this redisplay, the count of toasts waiting (24 keys). Built again, it measures only texts it has not met: the cache `statusbar-widths` (256, least recently used out) keeps each width per text, face properties, face and layout key, so a cursor move measures the new position alone, and a long branch is cut by halving. A segment that says the same again gives the same string (`drgnx-statusbar--texts`, per segment id), whose width is kept by the string object (`drgnx-statusbar--width-of`, weak), so the fit's repeated widths allocate nothing; a bar too wide drops its segments into one list of cells and makes its lists once; the row's font height comes from `drgnx-pixels-font-metrics` (one `font-info` per font name) |
| `statusbar-position` (`drgnx-statusbar.el`) | window | the point it shows (the window's, or the buffer's when the window shows another), the change tick, the narrowing, the selection, whether you are in it or the large-file flag (7 keys) |
| tab buttons (`drgnx-chrome--buttons`, `drgnx-chrome.el`; a plain table, weak on the frame) | frame | the tab's box, `drgnx-pixels-generation`, the frame's character cell, rounded corners or `drgnx-look-icons` change: a tab line made at every tab switch reuses the overflow and split buttons and their measured width | — |
| tab lines (`drgnx-chrome--tab-lines`, `drgnx-chrome.el`; weak on the window) | window | what the line shows changes (`drgnx-chrome--tab-line-key`: its tabs, names, modified flags, the width, the settings it is drawn with, the enabled themes and the row's colour). A theme enabled or disabled sets every frame's chrome again (`enable-theme-functions`): nothing else an editor reads moves then, and the shown tab's lift is painted in the row's colour | — |
| `topline` (`drgnx-topline.el`) | frame | the editor buffer, its directory, file or breadcrumb project cache, the frame's width, the drawn title, the glyphs, the count of folders whose repository the git cache knows, or one of the three hint commands or its keys changes, or an epoch moves (16 keys; the git cache itself is read only to build) | the status bar's `buffer-look` (its `vc-mode` text) and `git`; while the status bar is off, the line's own `drgnx-git-changed-functions` hook moves `git` for the root that was read. Named through constants (`drgnx-topline--look-epoch`, `--git-epoch`), because the build compiles the file alone | `buffer-look` (per buffer, `:redisplay`: `after-change-major-mode-hook`; watches `vc-mode`, the encoding, `tab-width`, `indent-tabs-mode`, `drgnx-statusbar-indent-vars`, the modal state, evil's tag, trust, the large-file flag `drgnx-large-file`), `flymake` (per buffer: `flymake-mode-hook`, a backend's report), `eglot` (per buffer: `eglot-managed-mode-hook`; the base: `eglot-server-initialized-hook`), `git` (per root: a branch or its ahead/behind changed), `misc-info` (watches `global-mode-string`, `mode-line-misc-info` and the two lists of what the bar leaves out), `statusbar` (`drgnx-statusbar--bump`; watches the glyphs, the Explorer's roots, the segment lists) |

**Other packages' entries** (`mode-line-misc-info`, `global-mode-string`) stay real time, the user's call, but are
formatted once per buffer per redisplay: `drgnx-statusbar--misc` is a key of the bar, made again for a buffer when a
seventh epoch, `redisplay`, moves (bumped on `pre-redisplay-functions`, which runs for each window before any is
drawn). It is formatted in each bar's own buffer, so an entry that reads buffer-local state (lsp-mode's `(:eval …)`
entries, a minor mode's conditional) shows each buffer's value; four windows on one buffer still format it once
(`drgnx-statusbar--misc-texts`, buffer → text, weak). An entry of strings and `:propertize` of strings with no `%` is
*static*: its text is taken when the entries are read, which is when `misc-info` moves or when `mode-line-misc-info`
or `global-mode-string` is not `eq` to the value read (a `let`, which moves no epoch, or a buffer-local value: two
`eq` tests per bar). Every other one is *live*, formatted and timed with `drgnx-timer-now`; when no live text in a
buffer differs from its last, the buffer's old string comes back, so the memo still hits. A live entry whose moving average (`avg += (ms - avg) / 8`, judged from the 8th
sample) passes `drgnx-statusbar-misc-slow-ms` is *slow*: the timer `statusbar-misc-slow` (1 s repeat, owner
`ui/face`, started only while a slow entry exists) formats it instead, in the buffer that is current then (the
selected window's: a slow entry shows that text in every bar until its next tick), and after 8 ticks in a row under
half the limit it is live again; with none left the tick cancels the timer. Reading the entries again forgets every
average. The slow set is written to `statusbar-slow.eld` in the state dir from the tick, never from redisplay, and
once more a second after the bar turns on when an earlier session left one (`statusbar-misc-report`,
`drgnx-timer-soon`, owner `ui/face`), so an entry that is gone stops being named; the doctor's `statusbar-misc` check
reads it and says how old it is. A flymake check's start (`flymake-start`, an `:after` advice added and removed with
the mode) moves `flymake` like a report does. Tests: `drgnx-statusbar/` (`a-memo-hit-allocates-nothing`,
`each-epoch-rebuilds-the-bar-*`, `a-live-entry-is-formatted-once-per-redisplay-for-four-windows-on-one-buffer`,
`a-buffer-dependent-entry-shows-each-buffers-own-value`, `a-let-of-global-mode-string-is-seen`,
`a-slow-entry-falls-back-alone`) and `drgnx-doctor/statusbar-*`.

**A keystroke's bar.** Point and the change tick are keys, so every keystroke builds the bar again; what that build
reads is kept so that it costs the segments, not the buffer. The line number (`drgnx-statusbar--line-cache`) and the
indentation scan of the first 300 lines (`drgnx-statusbar--indent-cache`) each keep LOW, the lowest position an edit
touched since they were made: a buffer-local `after-change-functions` entry (`drgnx-statusbar--note-edit`, added with
the first cache, taken out of every buffer when the mode turns off) lowers it, allocating nothing. An edit at or below
the line (below the 300 lines) keeps the answer; one above it, or a change no hook saw (LOW stays nil), counts again
from the top. The branch segment keeps its buffer's repository root (`drgnx-statusbar--git-root`) until the buffer's
file name is another string or the git cache finds a folder's root (`drgnx-git-roots-known`): the lookup builds file
names, and on every bar it allocated more than the other segments together. Tests:
`a-keystroke-counts-no-lines-from-the-top`, `an-edit-below-the-first-lines-scans-nothing`,
`the-branch-segment-finds-its-root-once-per-buffer`.

Each module activates its memo in its `:setup` (`drgnx-memo-activate`), so turning the module off empties it. The Live
view bumps by hand rather than by `:watch`: its tests and its use do not wait for the module's setup, and the sites are
all in one file. The segment and the header are read per redisplay; a hit allocates 0 (tests: `mod-sticky-hub-test.el`,
`mod-live-test.el`).

### Caches

`(drgnx-cache-define NAME &key key cap doc)` (a declaration, at the top level): `key` `object` is a weak `eq` table; a get checks `buffer-live-p`,
`window-live-p`, `frame-live-p` or `process-live-p` and drops a dead entry. `key` `string` is an `equal` table with an
LRU; `cap` is required and positive. A get stamps the entry; a put past the cap evicts the oldest stamp (a scan of the
table, on put only). `drgnx-cache-get`, `-put`, `-remove` and `-size` take the NAME and the key; `drgnx-cache-keys NAME` lists the keys (a pass over the
table, stamping nothing: not for redisplay). `drgnx-cache-peek` reads one value without stamping it, for a look that
is no use of the entry: a late process sentinel checking whether its result still counts (`wb/drgnx-git.el`). **Every cache has a
cap or is weak**; the docstring or `:doc` says which event or cap bounds it.

The workbench has two string caches, both activated by `core/workbench`: `git-status` (repository root → its status
plist, 16 roots; `wb/drgnx-git.el`) and `explorer-listing` (folder → `(MTIME . CHILDREN)`, 64 folders;
`wb/drgnx-explorer.el`). A root pushed out of `git-status` while its `git status` runs is not killed: the finished
run puts the root back (`drgnx-git--done` sees no entry and no earlier read of that process).
With the hub up the status is not read by that process: `drgnx-git-refresh` asks the hub (`git/letters`) and a repository's
letters are the rows of a hub-fed view in a hidden buffer (`drgnx-git--letters`, at most `drgnx-git-roots-max`, the least
recently refreshed dropped); `drgnx-git-status`, `drgnx-git-branch` and `drgnx-git-unread-p` read those rows and
`drgnx-git-changed-functions` run after each patch.  The buffer has no window, so its env is the selected window's class
(`drgnx-view-env-register` HEADLESS).  `drgnx-git-shown-functions` name the folders that get a mark row (the Explorer's).
The hub-fed Explorer marks its rows from the statuses read on the subscribed connection, so every subscribe asks for
its roots' letters too (`drgnx-explorer--rows-subscribe`): at attach, when the hub is up again, and when the roots
change (Open Folder, `drgnx open`).

With Nidhogg's framing on (`nidhogg-workers-framing`), the status process is framed as `records` split at NUL
(`drgnx-git--frame`) and its batches are read as they arrive (`drgnx-git--batch`) into an accumulator on the process
(`drgnx-git--acc`); the sentinel takes the result from it instead of from the process buffer, and every other rule of
`drgnx-git--done` (the rerun, a stale run, eviction) is the same. All batches come before the sentinel, so the buffer
`drgnx-git--done` kills holds no batch still to be delivered. A rename (`2 …`) is followed by its origin path as a
record of its own, possibly in the next batch: the accumulator carries that. Without the feature or with the switch
off (or if the reader refuses), the output goes to the buffer and is parsed at the sentinel, as before; both paths
use the same record reader, so they give the same status (`test/unit/git-records-test.el`). A folder the Explorer shows
is got on every render and stays recent; a tree with more than 64 expanded folders re-lists the oldest on each
render (an `mtime` check, then a directory read).

`core/drgnx-file-stream.el` lists a local folder's files in batches (`git ls-files -z` through the same `records`
framing in a repository, `nidhogg-directory-files-async` elsewhere), only with the feature and the switch on. The git
processes of the listing and of the status run decode as `utf-8-unix` whatever the session's default: Nidhogg frames
only a process whose own coding has no state, and a C locale's default (`undecided`) has, so the stream would be refused
there and the synchronous path run instead. Find in Explorer (`drgnx-explorer--find-load`, one generation per listing,
a late batch is dropped) uses it with no hub, and keeps its synchronous path otherwise and for a remote folder; with
the hub up a local root's matches are the hub's (`search/files` by name, at most 1000 per root), filtered nowhere in
Lisp.

Quick Open (`core/drgnx-quick-open.el`) matches and ranks nothing in Lisp: the hub ranks the project's files
(`search/files`) and the table shows its rows; with no hub, or on a remote folder, it is `project-find-file`. It
touches vertico's `vertico--input` and `vertico--exhibit` to show a patch as it lands. It reads with its own completion
style, which keeps the hub's candidates as they are (a user's prefix or orderless style would filter them a second
time). Not checked under `vertico-buffer`.

### Declarations, activation and ownership

`drgnx-epoch-define`, `drgnx-memo-define` and `drgnx-cache-define` are **declarations, like `defvar`**: they go at
the top level of a file (`core/` or `modules/`), run once at load, and are never undone. They have to be
declarations: `drgnx-epoch` and `drgnx-memo` read them when the code that uses them is expanded or compiled, and a
definition inside a `:setup` runs once at load from source but once per setup when compiled
(`eval-and-compile`). They are listed in `drgnx-memo--registry` and `drgnx-memo-census`, and the fingerprint does not
treat them as owned registrations. An epoch keeps its count across a redefinition.

What a module **owns** is what has a global effect, and it takes it in its `:setup` with one call:

```elisp
(drgnx-memo-activate 'git 'statusbar-bar 'git-status)   ; epochs, memos and caches declared above
```

For an epoch it installs the declared variable watchers (the first activation does; an epoch two modules activate
keeps them until the last is off). For a memo or a cache it records that its contents are emptied. Each step pushes
its undo (`drgnx-modules-push-undo`), so turning the module off removes its watchers and empties its memos and
caches, and turning it on again activates afresh. An epoch's count is not reset. The call does nothing recorded
outside a `:setup`, and an undeclared name signals. The fingerprint reads the live watches
(`drgnx-memo--watched`), so a test that leaves one is named by `test --leaks`.

`(drgnx-memo-census)` returns `((NAME KIND SIZE CAP) …)` for every memo and cache; `bin/drgnx test --soak` prints it
after each round and fails when a cache's SIZE passes its CAP. Tests: `test/unit/core-memo-test.el` (prefix
`drgnx-memo/`; the 0-allocation tests byte-compile the library's functions in place first, because the tests run on
source and an interpreted call conses).

## Views (`wb/drgnx-view.el`)

A view draws a buffer as keyed rows: one row per KEY, from START (the view's only marker) to the end of the buffer.
**Never erase, mark:** code that changes the model only marks the view (a hash put or a queue push, plus a timer
arm: cheap enough for a process filter), and the draw applies the marks in place, from the view's timer, only while
the view shows. A dirty row is deleted and inserted again at its integer start, a growing row gets only its new
characters, removed rows are deleted one by one. Row starts are integers relative to START; no row has a marker.
Undo is off.

### Declaring a type

```elisp
(drgnx-view-define 'my-list
  :render #'my-list--row          ; KEY → "text\n", or (BODY . SUFFIX)
  :grow #'my-list--grow           ; KEY BODY-LENGTH → the new characters, or nil to render again
  :sync #'my-list--sync           ; VIEW → marks (usually `drgnx-view-sync-rows')
  :slice 0.004                    ; draw in slices (nil: all at once)
  :key-test 'eq)                  ; or `equal' (the default)
```

`drgnx-view-define` returns NAME and stores a `drgnx-view-type` in `drgnx-view--types` (the fingerprint reads its
names). SLICE is nil or at most `drgnx-view-slice` (0.004 s); DELAY is the throttle (nil: `drgnx-view-delay`, 0.1 s;
0: the next timer pass; the first mark after a quiet spell draws one frame later, `drgnx-view-first-delay`); FOLLOW-TAIL keeps a window at the end; PATCHED (VIEW KEYS) runs after a draw with the keys
it drew or grew, to put the view's own overlays back. Two keys are for hub-fed views (`drgnx-view-patch-attach
... :type NAME`, rendering with `drgnx-view-patch-render`): ACK non-nil sends `view/ack` after every applied patch,
and EPOCH-RESET nil (default t) applies a patch of an older env epoch instead of holding it (a terminal's view: its
faces repaint in place). A definition made in a module's setup pushes the undo
`"view type NAME"`. A view looks its type up by name at each draw: once the type is removed (its module turned off)
the view draws nothing more, and a redefinition (the module on again, a reload) is picked up. No view is tracked.
`(drgnx-view-type-p NAME)` is non-nil while NAME is defined (a mode that attaches a module's view checks it first).

**RENDER** returns a string ending in a newline, or `(BODY . SUFFIX)` whose concatenation does: growth goes between
BODY and SUFFIX, and the view remembers BODY's length (`drgnx-view-body-length`). A row may span several lines.
**GROW** (KEY BODY-LENGTH) returns the characters to add at the end of BODY ("" adds nothing), or nil to render the
row again; a row rendered as a plain string, or a type without GROW, is rendered again.

### Attaching

`(drgnx-view-attach NAME &key buffer start)` sets the buffer-local `drgnx-view`, `buffer-undo-list` to t, and makes
START a marker (insertion type nil; default `point-min`). Attach after the major mode: a mode call kills the local
variable. START to the end of the buffer belongs to the view: text there that is no row is deleted by the first draw
(the self-check below). When START is `point-min` the buffer becomes read-only; otherwise each drawn row gets
`read-only t` and `front-sticky (read-only)`, so typing at START, inside a row, between two rows or after the last
row is refused (`text-read-only`), while text above START (replace's widgets) stays editable. A widget field that
ends exactly at START cannot grow at its end: end the text above START with a newline. Attaching adds the view to
`drgnx-view--live` (weak), whose views the workbench state store's events update (Visibility, below), and adds
nothing to a window hook. Attaching again removes the old view's rows first and releases its marker.

### Marks

| Call | Meaning |
|---|---|
| `(drgnx-view-reset VIEW KEYS)` | a new row set: every row goes, KEYS are appended (earlier pending changes are dropped) |
| `(drgnx-view-append VIEW KEYS)` | new rows at the end |
| `(drgnx-view-insert VIEW KEYS &key after)` | new rows right after AFTER, a drawn or pending key; nil: at the start; any other key: at the end |
| `(drgnx-view-remove VIEW KEYS)` | rows go (a pending row's followers take its place) |
| `(drgnx-view-dirty VIEW KEYS)` | rows to render again; KEYS t: every row, patched, never erased |
| `(drgnx-view-grow VIEW KEY)` | the row only grew at the end of its BODY (a pending `dirty` wins) |
| `(drgnx-view-touch VIEW)` | the model changed: SYNC runs at the next draw |

A key already shown or pending is left where it is by `append` and `insert`. Structural marks queue as
`(OP KEYS AFTER)` and are worked out in order at draw time, so a burst of marks costs one pass. Every mark arms the
view's draw (`drgnx-view--arm`); nothing draws from a mark, so a mark from a process filter, a sentinel or
`post-command-hook` only marks.

`(drgnx-view-sync-rows VIEW KEYS SIG)` is the SYNC helper: it diffs the ordered KEYS against the drawn and pending
rows. A row whose `(funcall SIG KEY)` is not `eq` to the signature stored at the last sync is dirty (a vector is
compared element by element, with `eq`, so a fresh vector of the same values is unchanged). New keys are inserted,
missing ones removed; a row that moved (outside a longest run kept in order) is removed and inserted, and when more
than half the rows moved, or KEYS share no key with the rows (a new row set: another file's Outline), the view is
reset instead. A reset appends the new rows after the ones that go, so window start and point (Keeping places) fall
to the first new row: a new row set starts at the top. (Inserted at the start instead, they fell back to the last
new row: UI audit #3.)

### Drawing

A draw (`drgnx-view--draw`) runs SYNC when touched, the self-check, then two steps:

1. **The fold** applies the structural marks to the row vectors only; the buffer does not change. A row that goes
   stays as an entry marked `gone`, a new row is an empty entry marked `new`. The vectors are rewritten in place
   when new rows only go at the end (appends and removals), and grown by doubling only when full; an append to a long
   view copies nothing. Otherwise (an insert before a row that stays) fresh vectors are made. Marks that only add
   rows at the end (no row goes) fold in `drgnx-view--fold-tail`, which visits only the new rows: the entries already
   there, rows left to delete between slices included, stay as they are (`drgnx-view/an-append-folds-only-the-new-tail`
   counts the entries a fold visits).
2. **The sweep** works entry by entry in buffer order with one running shift of the starts: `gone` is deleted,
   `new` rendered and inserted, a dirty row deleted and inserted again at its integer start, a growing row gets an
   `insert` before SUFFIX. Dirty marks are moved onto the entries first (`patch` wins over `grow`). When every entry
   is done, the empty entries are dropped and the index follows the rows that moved.
   A slice costs the rows it passes, not the view's length. The sweep over every entry starts at `lo`, the first entry
   that may have work (a mark lowers it, the sweep moves it to where it stopped), so the rows done by earlier slices
   are not walked again. A slice that stops after a changed row does not rewrite every start after it: it leaves that
   shift to the next one (`shift-at`, `shift`; `drgnx-view--at` adds it to a start), which takes it on as it goes.
   When a sweep would leave two shifts (the window's rows above or below the one left), the shorter run of starts is
   written. Code that rewrites the vectors (the fold, the compaction) applies the shift first. Before this, a slice
   of 8 rows on 64,000 rows cost 3.9 ms of CPU against 0.13 ms on 2,000, and drawing a large Search view was
   quadratic in its rows (`drgnx-view/a-slice-costs-its-rows-not-the-rows-before-or-after`).

It returns the number of rows drawn, grown or removed, clears the modified flag and calls PATCHED. It binds
`inhibit-read-only` and `inhibit-interaction`. A RENDER or GROW that signals draws the row `⚠ KEY: MESSAGE` in the
`error` face (KEY printed to 60 characters); the first error of a view (also from SYNC or PATCHED) is pushed onto
`drgnx-signal-errors` as `"view NAME: MESSAGE"` (kept to 20), later ones are not recorded again. Errors are never
raised. Between two slices the vectors always describe the buffer: `key-at`, `row-start` and the self-check stay
right while work is left.

`(drgnx-view-draw-now VIEW &optional KEYS)` draws everything at once, even when the view is hidden (`g` and tests); it
returns 0 for a view object no longer attached to its buffer, or whose type was removed. With KEYS (a list of row
keys) it does only the work on those rows, in the caller's own redisplay (the Work map's selection move); the marks of
the other rows stay, the view reports itself pending, and its own draw takes them.

**Self-check:** before a draw, when the region (START to the end of the buffer) is not as long as the entries, a
foreign edit moved them: the view deletes the region, draws every row again before the pending changes, and counts
a `:full-draws`.

### Drawing live: the timer, the frame budget, visibility

**The timer.** A mark arms `(drgnx-timer-soon (cons 'drgnx-view BUFFER) FIRST #'drgnx-view--draw-buffer :args
(list BUFFER) :min-interval DELAY :owner BUFFER)`, FIRST `drgnx-view-first-delay` (16 ms, one frame; at most DELAY):
the first mark after a quiet spell draws one frame later, and a stream draws at most once per DELAY. The frame's wait
is the guard against a half burst: the hub writes a new search's reset and its first rows one after the other (1–3 ms
apart, separate reads), and a draw at the end of the reset's batch would flash the list empty and then hold the rows
for a throttle. Before 2026-11-10 the first draw waited the whole DELAY: 100 ms on every change after quiet (a
search's first rows came 115 ms after it started, 11 ms of them the hub's). A type with DELAY 0 arms `soon` with 0 and no min-interval. `(drgnx-view-hurry VIEW)` arms the draw at the
next timer pass whatever the DELAY, replacing one armed for later: for a change the user asked for and waits to see
(the Work map's answer to a layout command; live changes keep the throttle). A slice that leaves work re-arms a second key,
`(drgnx-timer-start (cons 'drgnx-view-more BUFFER) (drgnx-timer-chain-delay) …)` (0.0, or 16 ms while input is
pending or the links have run back to back for 100 ms: "A chain yields to input" under Timers), so the throttle never delays the next slice. A mark made
during a chain arms nothing (`--arm` returns while the continuation is pending): the next slice takes it, so one
view never draws two slices in one gap; re-arming the continuation also cancels a throttle armed during that draw.
A chain broken by hiding leaves no timer, and showing the view arms it again. Both keys are owned by the buffer
(killing it cancels them). Marks made by the view's own SYNC arm nothing (that draw takes them).

**The frame budget: one deadline, no queue, no priority.** A type with SLICE draws one slice per timer firing. The
slice's deadline is `drgnx-view--deadline` when it is still ahead of `(drgnx-timer-now)` (another view drew in this
timer pass and left time), else now + SLICE. Every 8 rows (`drgnx-view--check-every`; a clock read boxes a float)
the slice stops when the deadline has passed or `input-pending-p`. The first check comes after 8 rows, so a slice
draws at least `min(8, work)` rows, and its rows are a multiple of 8 except the last. Views ripe in one timer pass
share the deadline: a view that finishes early leaves the next the rest of the slice, and a view that finds it
spent in the same pass keeps it (it draws its first 8 rows and stops), so all views together spend one SLICE per
gap. The pass's identity is the key `drgnx-view-pass`: the draw that spends the deadline arms it, due a second ago
(`drgnx-view--spend`). Emacs runs only the timers ripe when a pass began, so it fires in the next pass, first of
all (a continuation armed after it may carry the same time), and clears the deadline (`drgnx-view/views-in-one-timer-pass-share-one-slice`). A view that finishes its work
past the deadline between two checks marks nothing (that would cost a clock read per draw): the next view starts
a fresh slice. Views are not queued or ranked: each one's timer fires in turn. Each slice draws the **visible rows first** (for each window on a visible frame, the
entries from the one at `window-start`, `window-body-height` of them), then the rest, each sweep in buffer order.
`:slices` counts the slices of SLICE types and `:max-slice-rows` the most rows one drew. When a draw leaves no view
with work (and the view is not stale), the gap is quiet: `drgnx-gc-gap` runs (when `drgnx-gc` is loaded) in a timer pass of its own, after the draw's, so a key
typed during the draw is read before the collection.

**Visibility: from the workbench state store.** `(drgnx-view-shown-p VIEW)` is non-nil when a window on a visible
frame shows the buffer. It has one source at a time. While `drgnx-state-mode` is on (core/workbench turns it on),
the answer is the view's `shown`, which only the store's events set: `drgnx-view--windows-changed`, subscribed in
core/workbench's setup on the `now` lane to `windows-changed`, `frame-visibility` and `frame-removed` (before the
store first observes), sets every attached view's `shown` from the store's records: some window the store recorded
(`drgnx-state-windows` over `drgnx-state-frames`, every terminal's frames) on a frame that `frame-visible-p` calls
visible shows the buffer. Attaching sets it the same way. For a stale view that shows now, the subscriber also arms
the draw. It only marks and arms, never draws: it runs inside the observation, possibly during redisplay (the
store's `now` lane). So a view shown only on another terminal's frame (a daemon with a graphical and a terminal
client) draws, and a stale view wakes when its frame is shown again (de-iconified: `frame-visibility`), not only on
a window change. The store observes at the end of each command and on window changes during redisplay, so a frame
shown again by the window manager alone is seen at the next command in it. With the store off (core/workbench
turned off), the answer is the live windows': the frames `next-frame` reaches from the selected one (that
terminal's) and their window trees, as `get-buffer-window` with `'visible` answers but without its window list;
then a stale view wakes only on its next mark. Either way the answer allocates nothing. A buffer whose rows Sjá holds
has no view: `(drgnx-view-buffer-shown-p BUFFER)` answers for it from the same source (the store's recorded windows
while the store is on, else the live windows), never `get-buffer-window`. A timer draw of a hidden
view sets `stale`, adds 1 to `:stale-skips` and returns: **a hidden view draws nothing and allocates nothing**.
While it is stale its marks arm no timer (they cost a hash put and the visibility read). No view adds a function to
a window-change hook.

### Keeping places

A draw keeps the buffer's point and, for each window showing the buffer (all frames), its start and point on their
row. It records each as an entry and an offset into it after the fold, and puts it back after the sweep: an entry
that was deleted falls to the next row (the previous one at the end), an offset longer than the row is clamped to
its last character, a position above START stays where it is. A point at the end of the rows stays at the end of
the last row, or, for a FOLLOW-TAIL type, at the end of the buffer, so it follows appends. The windows are moved
inside `drgnx-wb-with-owned-windows`, with `set-window-start W POS t` and `set-window-point`, so the jank guard sees
the view's own windows move.

Buffers that are not views keep places with the same idea:

```elisp
(drgnx-view-with-kept-windows (:key-at #'my-key-at :pos-of #'my-row-start)
  (erase-buffer)
  (my-insert-everything))
```

`(drgnx-view-save-places KEY-AT)` returns the buffer's point and each showing window's start and point as `(KEY
OFFSET LINE ROW-LINE)`, KEY being `(funcall KEY-AT POS)`, OFFSET the distance from the start of KEY's row (the first
line above POS with the same key) and ROW-LINE POS's line within that row. `(drgnx-view-restore-places PLACES
POS-OF)` puts each back at `(+ (funcall POS-OF KEY) OFFSET)`, but no further than the end of the row's ROW-LINE (a row
drawn shorter keeps the cursor on it, never on the next row); when POS-OF returns nil (the row went), at the start of
LINE, or of the last line when the rows now end above it. Dead windows are skipped, and the windows move inside
`drgnx-wb-with-owned-windows`. The macro is save, BODY, restore, and returns BODY's value. The Explorer and the
Buffers panel keep their places this way (keyed by path and by buffer), as do the Agents list and the Work space's
edits pane.

### Reads

`(drgnx-view-key-at &optional POS)` (the current buffer's view; a binary search on the starts that allocates
nothing), `(drgnx-view-row-start VIEW KEY)`, `(drgnx-view-row-count VIEW)` (rows in the buffer; between slices, rows
still to delete count), `(drgnx-view-pending-p VIEW)` (marks not drawn, or work left by a slice),
`(drgnx-view-body-length VIEW KEY)`, `(drgnx-view-shown-p VIEW)`, and `(drgnx-view-stats &optional VIEW)` →
`(:rows-drawn :rows-grown :appended :removed :slices :max-slice-rows :full-draws :stale-skips :draw-ms)`. `:rows-drawn`
counts every row rendered (patched, inserted or appended, an error row too); `:rows-grown` the rows that took GROW's
text; `:appended` the rows added; `:removed` the rows deleted; `:draw-ms` the milliseconds spent in draws that did
work. Without VIEW it sums every live view (`:max-slice-rows`: the largest).

### Consumers

- **The Search view in Symbol mode** (`modules/tools/drgnx-replace.el`, type `replace-results`, defined with its sidebar
  section; a text search is the hub's rows): DELAY 0, SLICE `drgnx-view-slice`, `eq` keys. A match's key is its plist;
  a file's header is `(drgnx-replace-file . FILE)`, made once per search. Arrivals append (a new file after its header)
  or insert after the file's last row; a new replacement text marks every match row dirty (headers stay); a new search
  resets the view. PATCHED updates the status line. Tests: `drgnx-replace/` in `test/unit/mod-replace-view-test.el`.

- **The model keeps streamed text as chunks** (`core/drgnx-agents.el`): a running `agent` or `thought` entry has `:chunks`
  (newest first) and `:length`, so appending a chunk costs a cons whatever the answer's size
  (`drgnx-agents/a-chunk-costs-the-chunk-not-the-answer`). `(drgnx-agents-entry-text E)` joins them into `:text` once and
  keeps it until the next chunk; `(drgnx-agents-entry-length E)` reads the length without joining. Code that reads an
  answer's whole text goes through `drgnx-agents-entry-text`. The turn's end, `agents/get` and the hub's `agent-entries`
  flush join every entry first (`drgnx-agents-join-text`), so a done entry and the wire carry a whole `:text`. The
  panel (`modules/tools/drgnx-agent-panel*.el`) draws a session from the hub's own rows, not from these entries.

- **The agents list** is the view type `agent-panel-list` (`modules/tools/drgnx-agent-panel-list.el`, part of
  `tools/agent-panel`): one row for each mirrored session, keyed by its hub id, its signature the name, status, context
  percent and the counts of what waits. `drgnx-agents-changed-functions` marks the view (`drgnx-agent-panel-list-changed`,
  which also notes the time the session last changed for the layouts); a hidden list draws nothing, and
  `drgnx-agent-panel-list-buffer` (the dock tab's placeholder, `agents-view`) touches and draws it now. RET
  (`agents-open`) opens the panel of the row's session. Tests: `drgnx-agent-panel/agents-view-lists-panels`.

- **The Outline** (`wb/drgnx-outline.el`) is the view type `outline` (DELAY 0, `equal` keys, PATCHED `drgnx-outline--mark-current`), attached to its
  buffer when `drgnx-outline--buffer` makes it. A refresh builds imenu's index once and makes the rows integers:
  `drgnx-outline--flatten` reads each marker's position and releases it with `(set-marker M nil)`, so no imenu marker
  stays in the source buffer (PERF-M1; the test counts them over 50 refreshes of 2,000 definitions). Row keys are
  `(NAME DEPTH ORDINAL)`, ORDINAL counting the earlier rows with the same name and depth; a notice is the single row
  `(:notice TEXT)`. `drgnx-outline--refresh-1` fills `drgnx-outline--rows` (vectors `[NAME DEPTH POSITION KEY]`) and
  `drgnx-outline--table` (KEY → row), then calls `(drgnx-view-sync-rows view KEYS #'drgnx-outline--sig)`. The signature is
  whether the row is a group, so an edit that only moves definitions redraws no row, and a new definition draws one.
  The view keeps the Outline's point and window start on their row. The current-definition overlay is put back after a
  draw by PATCHED. The follow-the-edit timer is the layer's key `outline-refresh` (`drgnx-timer-soon`, idle, delay
  `drgnx-outline-delay`, owned by the Outline's buffer once it exists). Tests: `test/unit/wb-outline-test.el`,
  `test/unit/wb-outline-edge-test.el` (prefix `drgnx-outline`).

- **The Work space's views** (`modules/tools/drgnx-work-*.el`): the map, its side panel, the Board, the trail and the
  Timeline are hub-fed views (the hub draws their rows; `work-map` is left as the view type of a map with no rows, which
  shows a notice), and `work-review` draws its own; [work-space.md](work-space.md) has the rest. (The old Work graph
  and feed views are gone.)

### The invariant

`(drgnx-view--check VIEW)` is nil when the starts are the entries' actual extents: entry 0 starts at 0, every
non-empty entry ends with a newline just before the next start, an empty entry is a row to insert or a deleted one,
the index points at each row and row to insert (never at a row to delete), and the last start is the end of the
buffer. Otherwise it names the first fault. Tests: `test/unit/wb-view-test.el` (prefix `drgnx-view/`, including 200
seeded random marks checked against a plain list and an append that stays in place) and
`test/unit/wb-view-live-test.el` (prefix `drgnx-view-live/`: the timer, visibility, slices, places, all on the
virtual clock; slices replace `drgnx-timer-now` with a clock that steps per read, and since batch Emacs runs no
redisplay the visibility tests turn the store on with `drgnx-view-test-store-on`, inside `drgnx-test-with-state`, and
call `drgnx-state-sync` where a command's end or redisplay would observe; a frame shown again is a stubbed
`frame-visible-p`). Helpers in `test/fixtures/view-fixture.el` (`drgnx-view-test-with-type`, `drgnx-view-test--text`,
`drgnx-view-test--expected`, `drgnx-view-test--alloc`, `drgnx-view-test-store-on`).

### Mark, don't erase

A live view is never redrawn by throwing its rows away: `erase-buffer`, `tabulated-list-print` without UPDATE and
`delete-region` to `(point-max)` lose the scroll position, the selection and every row's identity, and cost a full
redraw for one changed row. Code that learns of a change marks the view. The lint
`drgnx-lint/views-never-erase` (`test/unit/lint-render-test.el`) fails on such a call in `wb/` and `modules/`
unless `test/lint-render-allowed.eld` lists it as `(:file F :in DEFUN :what CALL :kind KIND :why STRING)`, one entry
per (file, defun, call) with `:n` for more than one site. KIND is `document` (drawn once, on a user action),
`listing` (Explorer and Buffers, styled by jit-lock), `job-window`, `recovery` (the view core's own reset after a
foreign edit) or `migrate`, a live view whose `:until` names the task that moves it onto the view core. Counts can
only fall: the task that rewrites a site deletes its entry, and `drgnx-lint/no-stale-render-allowlist-entries` fails
on an entry that matches nothing. In the same way `drgnx-lint/garbage-collect-only-in-the-gc-owner` fails on
`garbage-collect` or an addition to `post-gc-hook` anywhere but `core/drgnx-gc.el`, `harness/` and `test/`: one
owner decides when to collect.

### Hub-fed views: the env (`wb/drgnx-view-env.el`)

A view whose rows the hub builds (docs/develop/hub.md, "Rows") registers its buffer with
`(drgnx-view-env-register VIEW BUFFER RESUBSCRIBE)`. The module then tells the hub, by `view/env` on the subscribed
connection, what it needs to fit and colour the rows: per display class the buffer shows in (display kind, scale and
the buffer's effective fonts, measured in the view's buffer after `text-scale` and face remapping, whichever buffer
is current when they are asked: `face-font` reads the current buffer's remapping, and a class read in the agent
panel's buffer flipped the Explorer's), the fonts per role
(`ui`, `code`, `card`: file, size, ascent, descent, average and space widths), the cell, `width_px` (the narrowest
live window of the class: one buffer holds one fit; a GUI window with no right fringe gives a column less, which
Emacs keeps for its truncation glyph), the palette roles the SVG writer colours from (read from faces,
through `core/drgnx-color.el`), the terminal's width table, the time zone and reduced motion.

- **The epoch is the editor's:** one counter per (view, class), one more for every env whose look changed. A width
  change alone keeps it, so the hub answers a resize with `replace`s, never a reset. `drgnx-view-env-epoch` reads it.
- **One message per kind of change.** A theme change sends each (view, class) one env (`enable-theme-functions`,
  `disable-theme-functions`); a resize is debounced through `drgnx-timer-debounce` (0.1 s idle: never inside a follow); `text-scale` in the view's
  buffer makes a new class, and the class it left is forgotten.
- **A view a window starts showing sends its env at once.** A view registered before any window shows it (a command
  makes its buffer, then shows it) has no env, and the hub builds nothing for it. When a window starts showing it
  (`window-buffer-change-functions`, which redisplay runs after the command), its env goes from that hook, not after
  0.1 s idle. A command that opens a view and waits for its rows never idles. No timer is used, so nothing runs
  inside a follow.
- **Reconnect:** on `drgnx-hub-connected-functions` every live (view, class)'s env is sent again, then the view's
  RESUBSCRIBE runs: a restarted hub holds no env and builds nothing until then.
- **Glyph asks:** the hub's `view-glyphs` (chars its font file lacks, or a role with no file) is answered with
  `view/glyphs`, each (font, char) measured once in the view's buffer and cached (at most 4096, then emptied).
- **Owners:** the global hooks come with the first registered view and go with the last; a view is forgotten with
  its buffer (`kill-buffer-hook`) or by `drgnx-view-env-unregister`, and the owning module's teardown calls
  `drgnx-view-env-teardown`.

### Hub-fed views: inserting the hub's patches

`(drgnx-view-patch-attach VIEW CLASS :buffer B :start S :epoch E)` makes a buffer show the hub-built rows of one
(view, display class): a view of the type `drgnx-view-rows`, whose rows are stored by key as the `view-patch` events
carry them. `drgnx-view-apply-patch` (on `drgnx-hub-event-functions` while a hub-fed buffer lives) only stores rows
and marks the view (`reset`, `insert`, `dirty`, `remove`), so the throttle and the 4 ms slices stay the view core's.
Hub-fed views do not call `drgnx-view-sync-rows`.
`(drgnx-view-patch-detach)` makes the buffer no longer hub-fed (its pair forgotten, its Sjá instance closed) and leaves its
view and rows; the Search view uses it to go back to rows of its own for a symbol search (the server's edits).
`(drgnx-view-patch-pause BUFFER ON)` stops applying patches to a buffer (a terminal's copy mode): they are kept, at
most `drgnx-view-patch-paused-max` (256), and applied in order on resume; past that the resume sends `view/resync`.

- **The rules**, in order (`drgnx-view-patch--decide`, pure; `drgnx-view-patch--accept` keeps the books, tested in
  every order of arrival, disconnect, reconnect, env and selection): a patch whose `hub` is not the last reset's, or
  before the pair's first reset, is dropped, and so is a reset of that hub that is not newer; an epoch behind the one
  this editor sent (`drgnx-view-patch-env-sent`, called by `drgnx-view-env`) is held (at most 64) and the view dims
  without a layout change; a reset at the current epoch drops every held patch; a `base` older than the version is
  dropped silently; a newer `base`, or a row naming an image the view lacks, sends `view/resync`, at most one
  outstanding. An env sent as a new pair (`:attach`: a new buffer, or a view shown again after no window showed it,
  whose class `drgnx-view-env` forgot) makes the hub start the pair over at version 1, so `drgnx-view-patch-env-sent`
  forgets the buffer's version and hub then too: the hub's first reset is applied, not dropped as older (the Explorer
  stopped changing once the sidebar was hidden and shown again). On `drgnx-hub-disconnect-functions` every hub-fed view dims (`drgnx-view-stale`; keys still work) and
  forgets its version and hub.
- **Rendering a row:** faces only when interned, a face, and `drgnx-` or one of `drgnx-view-patch-faces`; text
  properties only `drgnx-` ones and `drgnx-view-patch-props` (`help-echo`, `mouse-face`, `invisible`; `intern-soft`,
  never `intern`). A stop's placeholder
  character shows one shared `(space :align-to (PX))` per PX; an image's shows the image (an id-keyed cache, at most
  256, evicting only ids no row names), or its alt on a terminal; a height is a `line-height` on the newline (the default line height is read once per draw pass, at the first row that has a height, not per row; the next pass reads it again). A run
  `s:<id>` names a style the patch's `styles` sent (kept until the next reset; one the view lacks sends
  `view/resync`): an ansi foreground is the face `drgnx-term-color-N`, the rest one anonymous face per distinct
  style from an LRU of `drgnx-view-patch-style-face-max` (4,096) entries (docs/develop/hub.md, "Rows"); faint adds
  `drgnx-term-faint`. A change of a colour face of the terminal outside a theme change (`set-face-attribute` of
  `drgnx-term-default`, `drgnx-term-cursor` or `drgnx-term-color-N`, Customize) does the same once its 0.1 s debounce
  passes (`drgnx-term--face-touched`, advice on `set-face-attribute`). `drgnx-view-patch-repaint` draws every row
  again from the faces as they are (a theme change in a view whose type has `:epoch-reset nil`), the LRU emptied, with no message to the hub. A terminal's patch also
  carries `term` (cursor, alt screen, mouse tracking, title): the inserter keeps it (`drgnx-view-patch-term`) and
  draws the cursor's row again, so the view type's PATCHED can place the cursor after the draw.
- **The fit guard:** a row with a stop is measured once (the text before its first stop, `string-pixel-width` in the
  view's buffer), dressed as it is drawn: the row's faces (a proportional face measures as itself, not the default
  font), face remaps and images at their picture's width. A segment wider than the stop is cut again by the same
  measure (`drgnx-view-patch--fit-faced`, padded, so later positions keep their place, with padding displayed as
  nothing: drawn spaces would end the segment past its stop, whose `:align-to` then takes no width), dressed again and reported by
  `view/measured` under the roles the hub measured the segment in (the row's `fonts`, joined as
  `drgnx-view-patch--roles-key` does), after which the hub fits that string by the editor's width. A row that fits costs one measure.
- **The stale shade** is the view's own state, put back by PATCHED after every draw; the classes (selected, match,
  lit, dim) come from the model, on each node's span ("Keys through the model" below).
- A view moved onto hub-built rows has no Lisp path left to fall back to (render offload Task 34 removed the switch,
  `drgnx-view-old-path`, and what it guarded); in an Emacs without Sjá a view whose keys need the model says so.
- **A view of its own around the hub's rows** (the agent panel): `drgnx-view-patch-attach … :keep t` keeps the
  buffer's view; its type renders a string key with `drgnx-view-patch-render` and its own keys itself, and the buffer
  sets `drgnx-view-patch-apply-function` to place the rows. The panel's (`drgnx-agent-panel--apply-rows`) rewrites a
  patch's ops before the stock apply: a reset removes the hub rows there were and inserts the new ones after the rows
  above the transcript (header, chips, strip, pinned cards), an insert after no row goes there too, and the cards,
  queue and composer stay below the anchor row `(:rows-end)`. The panel is hub-fed only while the subscribed
  connection is up when it is made; it still keeps the entries (cards, pins, the step at point) and tells the hub
  its look (`agents/panel/look`: the step types open, the rows opened or folded by hand, `older` for the window before;
  `docs/develop/hub.md`). Navigation and fold state move to the native view model later.
- **The agent mirror** (`core/drgnx-agents-mirror.el`) patches its transcript in place: an entry's cell takes the
  patched entry (`--complete-blocks`), a new index extends the list.
- **One buffer per class:** a view shown in two classes (two monitors at two scales) gets an env and a reset per class
  from the hub. When its buffer sets `drgnx-view-patch-twin-function` (the Explorer does), `drgnx-view-env` gives each
  class but the buffer's own a twin: a buffer the function makes, set up as the view's (mode, keys, the handlers
  after a draw) and attached to (view, class), so each monitor's windows show their own class's rows. The windows of
  the buffer's class show the buffer, the others their class's twin (dedication kept); a twin whose class no window
  shows goes, and so do the twins with the view. When no window shows the buffer's class, the buffer takes the first
  class shown (its twin goes first). A view without the function keeps one buffer, which holds the rows of the class
  it is paired with in every class (one fit). `(drgnx-view-env-twin CLASS PREFIXES SETUP)` makes a module's twin: the
  view buffer's major mode, its nav locals, its locals named with PREFIXES (copied as made and again before each
  command there, a marker or overlay never), attached to (view, CLASS), the handlers after a draw, then SETUP. A twin
  is marked (`drgnx-view-patch-twin-p`) and left out of a module's buffer finders: it subscribes nothing. Twins: the
  Explorer, the Work map, trail, Timeline, detail and Board, the Extensions list, and the Search view, whose twin is a
  mirror of its results (its query on the header line, no fields or tick boxes; Next/Previous Match and File and a
  visit run there, the other Search commands are refused). The agent panel's twin holds the hub's rows of its class
  between the panel's own rows (header, chips, cards, composer), which it draws from the panel's state (taken before
  each of its own rows and each command, given back after a command; the strip's width is each buffer's own); its
  own rows follow the panel's through `(drgnx-view-mirror VIEW OTHER PRED)`: an insert, remove, dirty, grow or touch
  of a key PRED accepts in either view reaches the other (the hub's string keys stay each class's). Git letters need
  none (headless).
- **A class change** (`text-scale`, a font or a scale): `drgnx-view-env` re-pairs a buffer shown in one class with
  its new class (`drgnx-view-patch-reclass`) before that class's env goes out; its rows stay on screen until the
  class's first reset.
- **The rule rows** run on the fixture view `rows-demo` (`test/fixtures/rows-demo-fixture.el`: a real hub, a
  test-hooks build, whose `__test_view_rows` gives the rows; `drgnx-rows-demo-with`, `-open`, `-feed`, `-settle`), for
  later areas to call for their views: a look change mid-stream, two classes, a face override after a patch, a dropped
  patch and a lost image, a hub restart (the hub's process killed and a new one started: the view dims, the new
  instance starts it with a reset, an old instance's late patch is dropped; `drgnx-rows-demo-restart-hub`)
  (`test/unit/view-patch-test.el`); the fit check, row heights against `window-line-height`,
  `text-scale` and two GUI frames at font sizes 1x and 2x (`test/ui/rows-fit-gui-test.el`, runnable from a checkout with only the hub built, macOS included).

**The native view model.** A view whose keys move a selection also gets its model (`view-model`, docs/develop/hub.md
"The native view model"), which Sjá, in Nidhogg (`nidhogg-views.el`, loaded by `require`), holds and answers keys
from. drgnx never parses it: Nidhogg's reader pushes a line that starts `{"event":"view-model"`
to Sjá itself (`:raw-prefix` with `:raw-to-sja`), so it never becomes a Lisp string; there is no path that hands it to
Lisp. A Search window move's line was 1.2 MB, 87 % of what a page consed, and the reason the full
collection came every ~42 pages (with the push and the match nodes' paths cut, 2026-11-11, pinned, release hub, 3
runs: a page conses 224 kB, was 1540; page p50 24.6 ms, was 36.6; no page with a collection, was 1 in 12). Its batch entry carries Sjá's answer, which goes to
`drgnx-view-model--pushed` (the same decisions as after `nidhogg-view-push`); Sjá's refusal is reported by the
connection's guard, as a failed push is. The reader ends a batch before such a line, so it reaches Sjá after every
message before it.
- **Instances:** every hub-fed buffer opens an instance of its view in Sjá at attach (`drgnx-view-patch-handle`),
  closed with the buffer or at teardown; the view (its queue and stream in Sjá, and `drgnx-view-model--views`, the
  editor's side: an outstanding resync) goes with its last buffer.
- **The envelope's rules** are Sjá's (sja/README.md "The queue"): a reset of a new stream (base 0, or another hub)
  restarts the view under a new generation; a reset that is not newer, another hub's diff, one before the first reset
  or an old one is dropped; a gap answers `resync`, and Lisp asks `view/resync {view, model: true}`, one outstanding.
- **Applied at the draw:** Sjá queues models in arrival order (at most 64 or 16 MiB; past that the queue goes and the
  push answers `resync`). A row patch that names `model: N` tells Sjá (`nidhogg-view-named`) and touches its view; the
  draw's first slice (the type's SYNC, `drgnx-view-patch--sync`) drains the queued models up to N
  (`nidhogg-view-drain`), then inserts the rows, so a key answers from the model that is drawn. A model no row patch
  names applies on the view's own timer (`(drgnx-view-model . VIEW)`, `nidhogg-view-due`) one frame later after
  a quiet spell (`drgnx-view-first-delay`), else at most once per `drgnx-view-delay`; one a patch named waits for that patch's draw. A model that does not apply at the drain drops the queue and
  asks for a reset.
- **The hub goes:** `nidhogg-view-hub-lost` drops the queues and streams and marks every view stale (dimmed with the
  rows), and keys keep moving on what is drawn.
- Tests: `test/unit/view-model-test.el` (Sjá's decisions; every order of model, rows, timer, key and draw; keys with
  every door to the hub shut; a full queue), `test/unit/hub-client-frame-test.el` (the line whole and unparsed on both
  paths, cut anywhere) and `test/unit/view-model-hub-test.el` (the real hub: the line reaches Sjá unparsed with
  framing on and off). Without Sjá they skip.

**Keys through the model (`wb/drgnx-view-nav.el`).** A hub-fed view's command is one line, answered in-process with
no hub call: `(drgnx-view-nav 'follow "up")`, `(drgnx-view-nav 'walk "team" 1)`, `'walk-to LIST N`, `'select ID`
(nil: none). It moves the buffer's instance in Sjá, puts point on the selection's span in every window, runs the
class step, and when the selection moved arms the trailing notice and runs `drgnx-view-selected-functions` (BUFFER
ID). `drgnx-view-nav-selection` and `drgnx-view-nav-field NAME &optional ID` read the model.
- **Classes on the card:** Sjá answers the nodes whose class changed; each class is a face by the descriptor's class
  name (`drgnx-view-nav-faces`, then `drgnx-view-nav-default-faces`: `drgnx-view-selected`, the kit's row selection
  `drgnx-row-selected` (inactive until the view's window is selected), `drgnx-view-match`, `drgnx-view-chain`, `drgnx-view-lit`, `shadow`
  for dim), put as an overlay on the node's span (the text whose
  `drgnx-view-patch-id-prop`, `drgnx-work-id` by default, is its id), never on the whole line. Rendering a row notes
  which rows hold which node (`drgnx-view-patch-ids`) and which nodes each row holds (`drgnx-view-patch-keys`, the
  index the class step reads, so a draw costs the rows it replaced, never a walk of every node drawn). Rows whose
  every node is dim share one run overlay: the step puts them in or out in buffer order, a stretch of consecutive rows
  at a time, and keeps its row table from step to step (thousands of rows dimmed a key allocate little: the perf row
  `view-select-dim`); after a draw,
  the rows it replaced get their nodes' classes again (PATCHED), so a selection made while a patch waits is still shown once the patch lands; after a reset (which deletes every row, point with it) point goes back to the selection's span. A view names a class with no face to draw none (the Explorer: its selected row is the workbench's, put back after each patch on the row of Sjá's selection, not on the buffer's point, which a patch arriving while another window has the focus can find a row off). Sjá dims off the selection only in a view with chain kinds or a lit list (the Work map, the trail); a search dims its non-matches in any view. `dim` is drawn over runs of whole rows: consecutive rows whose every node is dim share one overlay (`drgnx-view-dim-run`), split and joined as rows change; a dim node in a row with other classes gets its spans' overlays as the other classes do. A class's overlays leave out a span's boxed runs (a chip, `drgnx-view-nav--boxed-p`): a chip keeps its own background on the selected row, which an overlay's face would hide (`drgnx-view-nav/a-class-leaves-a-boxed-run-its-own-face`). A search over 6,400 rows is a few overlays, never one per row (the perf row `view-select-dim` and `drgnx-view-nav/search-dims-non-matches-in-runs` hold it). A hub-fed buffer's paragraphs run left to right (`bidi-paragraph-direction`, set at attach): rows have no blank line between them, so with the direction left to Emacs each redisplay after an edit above the window searched back to the buffer's start for the paragraph and scanned its display properties through every overlay (650 ms at 6,800 rows; `view-remove-above`). Each line still reorders right-to-left text. Row patches carry no
  selection: a removed row takes nothing with it. A view's own marks over the hub's rows go back on after the classes
  through `drgnx-view-patch-patched-functions` (VIEW KEYS), added buffer-locally (the Search view's tick boxes).
- **The selection on the rows Sjá holds:** a selected node whose spans fill its rows (a list's row, not a card among
  others on a line, which keeps its spans) is drawn as its whole rows, Sjá's `rowspans` (from a row's first character
  past its newline), chips and buttons included (`drgnx-view-nav-selection-style`). Where Glitnir draws it is one
  `row` block per window that shows the view (`glitnir-blocks`, radius 6): its fill lies beneath the rows' glyphs, so a
  chip or button keeps its own colours and the fill runs on, rounded, from edge to edge; `drgnx-selected` in the
  selected window and `drgnx-selected-inactive` in the others, following the focus (buffer-local
  `window-selection-change-functions`). A window that no longer shows the view, or the view's release or kill, leaves
  no block. Elsewhere (a terminal) one overlay per row covers the whole row in the class face
  (`rows-sja/the-selection-is-its-whole-row-chips-and-all`, `rows-sja/the-selection-block-is-per-window`).
- **The trailing notice:** the view's `drgnx-view-nav-notice-method` gets `(:view V :selected ID)`, or
  `(:view V :clear t)` for none, once the selection has been still for `drgnx-view-delay`, and at most once per
  `drgnx-view-delay` while a key is held (`drgnx-timer-soon`, owned by the buffer).
- **Windows:** a list longer than the hub sends whole is a window of it (`{name, ids, total, from}`): a trail past
  500 steps (`steps`, its last ones), a search past 20,000 entries or an Explorer past `drgnx-explorer-rows-window`
  (150; its rows too, and a scroll near their ends moves it) (`order`, its first ones). A key
  that stops at the window's edge gets `(ID . more)` from Sjá (`walk`, `walk-to`, and a `follow` whose link names a
  direction). The view then asks the hub for the window a step past that edge (half the window, at most
  `drgnx-view-nav-window-step`, 2,000: a page costs what it adds), or for a `walk-to` the window centred on its
  entry, `view/window` `(:view V :list L :from F)` (L: the walked list, or for `follow` the buffer's `drgnx-view-nav-list`, `"order"` by default, `"steps"` in a
  trail; F from Sjá's `(nidhogg-view-get H 'window L)`), once while one is asked, and keeps the key in
  `drgnx-view-nav--pending` (one per buffer, the newest wins). When a model whose window moved is drained
  (`drgnx-view-model--drained` calls `drgnx-view-nav-drained`), the key runs again; point goes to the selection
  after the rows drawn from that model. Nothing waits for the hub: keys pressed meanwhile answer from the window
  held. The hub keeps the from per (view, list) and its builder sends the model with that window; a search that has not
  grown since sends the move alone (the nodes it adds, the ids it drops, the list: `Sent::move_window`, hub.md).
  One window per view means a twin shares it: the Explorer's twin (a dock on another monitor) pages it on scroll as
  the Explorer does (`drgnx-explorer--rows-scrolled` on its `window-scroll-functions`), and the other buffer, whose
  rows the move took, does not ask it back on the scroll the move caused (`drgnx-explorer--window-asker`); its user's
  next scroll does. Two displays far apart in one listing take turns (a window per class is a later step).
- **A broken view** (Sjá's breaker tripped after two panics): a key answers nil and the buffer posts a `render` `fail`
  condition keyed `(view-broken . VIEW)`, which the doctor's `views` row fails on; the view's last instance closing
  clears it. The doctor's `view-model` row fails on an Emacs without `nidhogg-view-push` (no Sjá, or a Nidhogg older
  than its queue, which has `nidhogg-view--call` alone).
- **No Sjá queue:** a `view-model` line that comes to such an Emacs is dropped (`drgnx-view-model-line` answers nil);
  the first fails one `render` condition, `view-model-missing`, naming `nidhogg-view-push` and `drgnx update`, so the
  views' keys never go dead silently and the filter never errors per line.
- Tests: `test/unit/view-nav-test.el` (the class on the card, a replaced row in every order of patch, draw and key,
  a held key's notices on the test clock, the clear notice, the hook on a move only, the broken view; `test/unit/work-trail-nav-test.el`: a 2,000-step trail
  paging at its edge with a held key).
- **The Explorer is the hub's view** (`drgnx-explorer-rows-attach VIEW CLASS`, made by `drgnx-explorer--use-path` when
  the buffer opens or the roots change; the view is `drgnx-explorer-hub-view-name`): the hub lists the roots and the
  open folders (`explorer/subscribe`, hub.md, asked on the subscribed connection `drgnx-hub--events`, where its env
  went), watches them, and draws the rows with their icons, git marks and who-is-here ordinals; the jit-lock painting is
  off. With the hub not up yet the buffer shows a line saying it waits (`drgnx-explorer--waiting`) and fills when the
  hub connects (the env's reconnect subscribes again); nothing is listed in Lisp. The commands that show it (Focus
  Explorer, View: Explorer) start the hub when none runs (`drgnx-explorer-start-hub`, `drgnx-hub-start-for-command`);
  a hook or timer never does. The GUI launch of `bin/drgnx` (`drgnx open`) warms the hub in the background once the window is up (`open_warm_hub`: a detached `ratatoskr ensure`, never waited for, off under DRGNX_NO_HUB_START), so the Explorer usually finds it running. Next and previous follow `down` and
  `up`, expand on an open folder follows `right` and collapse on anything but an open folder `left`; opening or closing
  a folder changes `drgnx-explorer--expanded` and asks the hub again. In the user's commands that open, close or
  reveal (`drgnx-explorer--await` bound: expand, collapse, toggle, open, a click, the Buffers view's reveal) the command
  then reads the subscribed connection alone for the answer, at most `drgnx-explorer-await-limit` (12 ms,
  `with-local-quit`), and draws it before returning, so the rows show in the key's own frame as the Lisp listing's
  did; past the limit, and in every timer, hook or follower path, the answer is drawn when it comes. The tail overlays
  (the ⋯ control, the git mark) are made only for rows within a page of what a window shows, the rest when scrolled to
  (`drgnx-explorer--rows-tails-in`). A row keeps clear only what its tail always draws (the env's `tail`,
  docs/develop/hub.md) and its who-is-here badge (the env's `badge`; the badge is an empty overlay's `after-string`
  above the tail's, so it comes before the tail): a clean row's name runs to the edge, and when it reaches the ⋯'s place
  (`drgnx-row-tail-short`) its tail leaves the ⋯ out and the pointer on the row draws it over the end of the name, as
  VS Code's hover actions (`drgnx-wb-cover-sense`, a Nidhogg mouse sensor on the row: one overlay per window that
  displays the name's characters from the ⋯'s place as a stretch to that place and the ⋯, so a click there lands on it;
  detached when the pointer leaves, removed by the module's teardown, `drgnx-wb-covers-setup`). The Buffers panel's
  close button does the same. A single root's row takes no line: the hub sends it as bare invisible text (no
  icon or chevron image, which a `display` property would show even on invisible text), and the Explorer hides its
  newline with one overlay and gives it no tail (`drgnx-explorer--hide-line`); typing is Sjá's `prefix` over the
  visible siblings; a row's node (`drgnx-explorer-node-at`) is the path over it, so the file commands work as before.
  A key first selects the row at point (a click moved it). Marks are Sjá's ticked set (class `ticked`), Find asks for
  the found files only (`only`), Refresh and a reveal ask again. **A remote root** keeps the Lisp listing
  (`drgnx-explorer--render-old` and its painting, frozen; the hub lists local folders only): with one among the roots
  the Explorer detaches (`drgnx-explorer--rows-detach`) and lists in Lisp until the roots are local again. The Lisp
  listing's tests set `drgnx-explorer--lisp-listing` to run it on local folders. Tests:
  `test/unit/explorer-rows-nav-test.el`.

### Hub-fed views: rows held in Sjá (`wb/drgnx-view-sja.el`)

A view whose rows Sjá holds never reads a patch in Lisp. The editor asks for it with `rows_in_sja` (`term/open` and
`term/attach` for a terminal, `view/env` for the others), and the hub sends each patch on the raw `view-model` line
`{view, rows: PATCH}`. Sjá's push decides it by the rows' rules and keeps the rows, styles and images; its answer
`(VIEW VERSION DECISION CLASS)` goes to `drgnx-view-sja-pushed`. An applied patch arms the draw and is acknowledged,
a resync is asked for, a held one dims the view, and a broken store (three resyncs within 10 s) fails a `render`
condition. A broken store starts over once, `drgnx-view-sja-revive-delay` (30 s) after it broke: Sjá forgets its books,
which closes its breaker, and the hub is asked for a reset from nothing (`view/resync` at version 0); the first patch
that applies again clears the condition. A store that breaks again waits again, so a bad stream costs the hub one reset
every 30 s, not a loop.

The draw (`drgnx-view-sja-draw`) asks Sjá for the edits that turn the region into the rows, `nidhogg-view-rows`
`draw`, and inserts them in one batch:

- it runs widened, with `inhibit-quit` bound;
- it confirms the batch with `drawn`. A batch never confirmed, or a region whose length is not Sjá's drawn state, is
  drawn whole next time;
- the windows keep their place, turned into (ROW . OFFSET) with `place` and back with `pos`. A window whose point
  was at the region's end follows the tail, once rows are drawn there (the first rows leave point at the region's
  start, so a view opens at its top). A window whose row went falls to the row now in its place (a marker put
  there before the edits, released after), not to the top;
- the text is read-only unless the buffer is.

The buffer keeps its `drgnx-view-patch` state (the pairing, epoch, styles and their faces, images, stale shade and
Sjá handle) with the SJA slot set, and no `drgnx-view`. A view's own properties go on per property the draw puts
(`drgnx-view-sja-prop-functions`), its own fit per stop (`drgnx-view-sja-stop-function`), and what follows a draw
over the span it changed (`drgnx-view-sja-drawn-functions`). The terminal is the first view on it
(`docs/develop/terminal.md`).

**The other hub-fed views on it.** `drgnx-view-patch-attach` with `:sja t` holds the pair's rows in Sjá where this
Emacs has them (`nidhogg-view-rows`); the Explorer, the Search view, the Work map, Board, Trail, Detail and Flow, the
Extensions list and Run and Debug attach so. Sjá keeps one row store per display class, so a view's twins in two
classes draw their own rows. A view's code calls the same helpers with VIEW nil (the buffer has no `drgnx-view`):
`drgnx-view-row-start`, `drgnx-view-row-end`, `drgnx-view-row-count`, `drgnx-view-key-at`, `drgnx-view-draw-now`
and `drgnx-view-hurry` answer from Sjá. After a draw the class step runs on what it drew: the draw names the rows
and node ids it drew, `drgnx-view-nav-sja-step` asks Sjá for each changed node's pieces (`spans`: cut where the
runs' faces change, so a boxed chip keeps its face) and for the dim runs (`dimruns`: consecutive rows whose every
node is dim, and the dim nodes of the other rows), and puts only the overlays; then
`drgnx-view-patch-patched-functions` runs with VIEW nil and the drawn rows' keys. A patch that reaches Lisp parsed
(a test's, or one sent before the pair's env) goes to Sjá as the raw line would (`drgnx-view-apply-patch`). The git
letters are rows read as data: `:sja 'data` holds them in Sjá and never draws them, and `drgnx-git-status` and the
branch read a row's property there (`prop`), with no row table in Lisp. The agents' editor-here feed and the agent
panel (the hub's rows among its own) keep the Lisp path for now.

**What stays in Lisp** (the user, 2026-11-14: nothing that does work per row or per update in Lisp, only commands,
keymaps, settings and the final insert or draw call):

- a face for a style (once per style, from an LRU);
- an image for an SVG (once per image);
- the insert itself and the windows' places;
- the messages to the hub.

A dock section is as tall as its rows (`drgnx-wb--fit-window`, `window-resize` only); the count is the view's own,
`drgnx-wb--section-rows`: the rows Sjá holds (`drgnx-view-row-count nil`, which a draw of the window's slice does not
all put in the buffer) or the inserter's, and no line of the buffer is counted for a view. A buffer that is not a view
keeps `count-lines`.

A folded section is one row under its tab line both ways (`drgnx-wb--fold-shrink` shrinks it or grows it back):
folded at the top of the dock and given the island header after (`drgnx-wb-island-refresh` resizes it then), it would
otherwise keep the island header in its height and have no row left (the Open header missing until a frame swap laid
the dock out again: `drgnx-live/echo-swap-keeps-the-whole-workbench`). The island header's tab line also grows once its font is
measured, after that refresh: the folded section's buffer resizes its window again whenever its body changes
(`drgnx-wb--fold-refit` on `window-size-change-functions`), or the row is left a few pixels under the Files header. The folded
row is buffer text, so its bar's filler ends at the body's edge (`drgnx-wb-bar`'s BODY): buffer text never paints the
fringe, and a filler on into it (as a header line's, which does) made the row wider than the body, so Emacs drew its
truncation arrow in the right fringe (Glitnir's `‹` under the scroll bar's strip).

A section fitted while its island header was still short (the title font not yet measured) is squeezed below its tab
and header lines once the header grows: its header line is drawn past its bottom and the section below draws over
that part. When the section grows to its rows, Nidhogg draws its tab and header lines again (stock Emacs keeps the old
pixels, since the rows' glyphs and places did not change: the notebook scene showed the Explorer's "Files" half
covered by the Open rows). `drgnx-ui-look-open-fit/a-squeezed-window-draws-its-header-line-when-it-grows` checks it
against a full redraw. The fit counts the window's chrome as its lines are drawn (tab, header and mode line, scroll bar
and divider), not as its height less its body: a squeezed window has no body, so that would take its whole height for
chrome and leave it short of its lines; one fit makes it hold them and its rows.

There are two recorded exceptions:

- **Generic `completing-read` through Vertico** keeps `drgnx-completion--format-candidate`, which dresses each
  visible candidate in Lisp. There is no row seam of ours there: the candidates and the prompts are other packages'
  as much as ours. The palette, which is ours, moves to Sjá: its candidates are loaded once per open
  (`nidhogg-view-pick`), and each key is one call that filters, scores, sorts and groups them in Rust; Lisp maps the
  answer's indices to labels and dresses each row once per open (`drgnx-palette--memo`, dropped at close, with the
  list closed in Sjá). The palette still shows through Vertico, so the dressing of its visible rows on each exhibit
  (`vertico--format-candidate` and our `drgnx-completion--format-candidate`, about ten rows) is part of this
  exception. An Emacs without `nidhogg-view-pick` keeps the Lisp sort (`drgnx-palette-sort`, frozen).
- **Your own terminal link patterns** (`drgnx-term-link`: an Emacs regexp and a target, or a Lisp function) run in
  Lisp over the text a draw changed, and only when you set some. The plain addresses (`drgnx-term-link-url`) are the
  worker's.
- **Find in Explorer on a root the hub cannot list** (a remote folder, or no hub running) lists and filters the files
  in Lisp (`drgnx-explorer--root-files`, the name filter in `drgnx-explorer--find-apply`). There is no Rust process
  to ask. A local root with the hub up is the hub's alone: `search/files` with `name` and the Explorer's `exclude`,
  its rows shown as they come (`:found`).

### The status bar's layout in Sjá (`modules/ui/drgnx-statusbar.el`)

Which segments fit the window and where the branch is cut are Sjá's (`nidhogg-view-bar`, nidhogg/sja's `bar.rs`). Lisp
measures each segment's text once (`drgnx-statusbar--w`, kept by the string), and the branch's characters once per
branch text (`drgnx-statusbar--char-widths`). It sends the widths, the drop ranks of `drgnx-statusbar-drop-order`, the
pads and the separators as one line of integers, and gets back the indices of the segments kept and the branch's cut
(its first N characters and whether the ellipsis follows). It then joins the texts it already has. The fit's steps are
the ones the guide gives: the drop order first, the branch cut to a short form, the others from the right, then the
branch as far as it takes; a terminal's bar counts columns and leaves out an ellipsis wider than the room. An Emacs
without the layout keeps the Lisp fit (`drgnx-statusbar--fit-lisp`, frozen).

The title row of a graphical frame is laid out the same way (`drgnx-topline--build-sja`): Lisp measures each item once
per memo miss and sends the widths with the search box's (a version 2 spec: its width, the 10 px gap and the room the
design keeps on the right for the chips); Sjá answers the items kept and the two gaps around the box, or the one gap
when the box does not fit. A row too narrow for its items loses them from its right end (the bar's rule), where the
Lisp layout let them run past the edge. The row's strings are memoized per frame on what they show (the memo `topline`, keyed on
the epochs `buffer-look` and `git` and the counts). Kept in Lisp: a terminal's title row (`--build-columns`, a few
column sums per memo miss; a terminal frame has no pixel layout to share), and the Lisp layout for an Emacs without
the bar (`--build-pixels-lisp`, frozen).

The tab line and the breadcrumb build propertized strings, which stays Lisp (UI), but nothing is made again that did
not change. Each tab is kept on its own (`drgnx-chrome--tab-lines`): its name, file, modified flag, whether it is
shown, the active group and the preview are compared by `eq` with what it was made from, so one changed tab is made
again alone, and the line is kept while every tab is. What the whole row is drawn with (the frame, its rows, the
themes and the row's colour, glyphs, icons, fonts, the window's width) is one vector compared the same way; a change
there makes every tab again. A window's breadcrumb is kept the same way on its buffer, file, root, symbol, modified
flag and short form (`drgnx-chrome--crumbs`). These are the epochs in effect: the objects themselves move when the
state does (a rename gives a new name string), so no watcher is needed and nothing is allocated on a hit.

## Modal core (`drgnx-modal.el`)

The engine-neutral half of modal editing; evil plugs into it (the `editor/evil` module, below), another engine could.
Nothing in it needs evil, and `test/unit/modal-core-test.el` drives it with a fake engine.

- **Maps.** `drgnx-modal-leader-map` holds the leader keys (`SPC …`, `C-w …`), `drgnx-modal-panel-map` the keys
  that exist only in panels. Both are emulation maps (`drgnx-modal--leader-alist`, `drgnx-modal--panel-alist`),
  switched per buffer; `drgnx-modal-order-alists` puts them in front of the engine's in
  `emulation-mode-map-alists` after `drgnx-keys--everywhere-alist` and before the AI ghost text's (the ghost's has
  its place whether or not it exists yet; the everywhere alist always gets the first place, and is off while there are
  no `:everywhere` keys: `drgnx-keys--set-everywhere` turns it off and takes it out until the next ordering), and `drgnx-modal-sync-engine` calls it after an engine starts.
  A module whose keys must beat the engine's too (Esc and `q` closing a pane, the quick-help card) adds its alist's
  symbol to `drgnx-modal-front-alists` when its map comes on and calls `drgnx-modal-order-alists`: those go right
  after the panel alist, before the ghost text's.
- **State.** An engine calls `(drgnx-modal-set-state STATE)` on every change (`normal insert visual visual-line
  visual-block replace motion operator emacs`, nil when no engine runs in the buffer). The leader map is on in
  `normal`, `motion` and the visual states, and in a panel's `emacs` state; the panel map only in a panel's `emacs`
  state. A buffer whose keys go elsewhere sets `drgnx-modal-keys-off` (buffer-local) and calls
  `(drgnx-modal-set-state drgnx-modal-state)`: neither map is on there in any state (the Live view does it while you
  drive the page, so `SPC`, `j` and `k` reach the page). The switches are buffer-local and are dropped with the
  major mode, so an engine calls `drgnx-modal-init-buffer` (the buffer's `drgnx-modal-initial-state`: emacs in forms and panels, insert in input
  buffers, else normal) in every buffer when it starts and after each major-mode change (or mirrors its own state with
`drgnx-modal-set-state`; the minibuffer is never modal: `drgnx-modal-init-buffer` leaves it alone). Panels, forms and input buffers are told apart by `drgnx-modal-panel-modes`, `-form-modes` (fields you
  type in: no modal keys) and `-input-modes` (shells and message buffers: start in insert or emacs state), with
  `drgnx-modal-panel-p`, `-form-p` and `-input-p`.
- **Indicator.** `(drgnx-modal-mode-line)` returns the state name (` NORMAL `, ` V-LINE `, …) in
  `drgnx-modal-normal`, `-insert`, `-visual` or `-emacs`, which inherit theme faces. It is one self-contained
  construct, `(:eval (drgnx-modal-mode-line))`, that any mode-line layout can place;
  `drgnx-modal-indicator-on` / `-off` add and remove it at the front of the default `mode-line-format`. The strings
  are made once (`drgnx-modal--indicator-texts`); redisplay only looks one up. The status bar takes the indicator out
  while it is on (it shows the state itself) and, turned off, puts it back only when an engine runs
  (`drgnx-modal-running`): with none, the default `mode-line-format` is left as it was before the bar.
- **Typing.** `(drgnx-modal-typing-p)` says whether a printable key types in this buffer: no engine runs here, or
  the state is insert, replace or emacs. Code that passes a key on to the buffer (a closing key) asks it instead of
  naming an engine.
- **Selection.** An engine sets `drgnx-modal-selection-function`; `(drgnx-modal-selection)` returns
  `(BEG . END)` from it, else from the active region, else nil.
- **Engines.** `(drgnx-modal-define-engine NAME :module M :start F :stop F)` registers one; called from a module's
  setup it records its undo, `(drgnx-modal-undefine-engine NAME SPEC)`, which stops the engine first when it runs (as
  a sync stops one: its stop, then every buffer's state cleared) and removes the definition while it is still SPEC.
  `drgnx-modal-engines` is one of the fingerprint's registries. A key profile asks for
  an engine with a top-level `:modal (:engine NAME :leader KEYS :default-map … :maps …)` (keys/vim.eld);
  `drgnx-modal-sync-engine` starts the engine the current layers need (once) and stops any other (a stop clears every buffer's state and
  removes the indicator, so `SPC` types a space again; an engine's start turns the indicator on), and
  `drgnx-modal-running` names it. `(drgnx-modal-mixed-p LAYERS)` is non-nil when a layer is of a profile without
  `:modal` (a Vim stack mixed with another editor's keys); `drgnx-modal-sync-functions` are called with the layers
  at the end of every sync, started or not. `drgnx-modal-suspended` (one element: the layers at the time) keeps the engine off
for those layers, however often the keys are applied again (Toggle Modal Editing); other layers end it. `:maps` says, per keymap, the states a key bound there must also work in
  (the key resolver reads it); `drgnx-modal-where` names a map for the key sheet ("" for the leader map, whose keys show plain; with VERBOSE it
  says where the leader works, from `:maps`: "normal, visual, motion state and panels", the Shortcuts "where" column).
  `drgnx-modal-default-notes` are lines the key sheet and `keys-report.eld` append to the conflicts: what the modal keys
  take from Emacs' defaults that the resolver does not report without an Emacs layer (the Leader Menu on `M-SPC`
  over `cycle-spacing`). `keys-report.eld` also carries `:modal (:engine :module :running :pending :suspended)` and
  `:leader-menu-key`, and is written again when the engine starts or stops (while modal editing is toggled off
  `:engine` is nil and `:suspended` t, and the leader's which-key labels go); `:module` is the engine's module (the
  doctor runs without the modal core); `:pending` is `:pending-layers` of keys.eld, read as data. The doctor's `modal`
  check reads them: "modal editing is off for this session" while toggled off.
- **Where keys go** (`core/drgnx-keys-modal.el`, pure, used by `drgnx-keys-resolve`). `drgnx-keys-modal-leader-p`
  tells a leader key (`SPC f f`, `C-w h`) from the rest; `drgnx-keys-modal-key-map` binds a leader key in the
  profile's `:map` (`drgnx-modal-leader-map`) whatever the entry says, any other key in the entry's map, the
  command's, `:default-map`, else the profile's; `drgnx-keys-modal-states` gives the states a `:maps` keymap works
  in; `drgnx-keys-modal-of-stack` finds the stack's modal layer (a `keys.eld` leader key goes in its leader map).
  A modal profile's entries for commands outside its layer's scopes are **extras**: their keys in a `:maps` keymap
  are bound next to the command's own layer's keys, never replacing them. `drgnx-keys-after-apply-functions` (abnormal
  hook, the layers) runs at the end of every `drgnx-keys-apply`; the core adds `drgnx-modal-sync-engine` to it.
- **Claims per state** (`drgnx-keys-modal-claims`). Once evil is loaded, `drgnx-keys-apply` reads evil's state maps
  named in `:maps` live (`drgnx-keys-modal-engine-maps`; drgnx never writes them, a map not defined is skipped) and
  passes them as `drgnx-keys-resolve :snapshots`, which meets every other layer's `global-map` binding with what a snapshot binds
  on its key (or a prefix of it, or keys under it), and every `global-map` or panel-map binding
  (`drgnx-keys-modal-panel-maps`) with the leader and panel maps' bindings of the resolution; without snapshots the
  `:claims` with STATES stand in, each on the engine maps whose states it covers. In a mixed stack there is no
  insert-state claim (Vim's insert keys are off there). The binding is kept; the conflict carries `:states` and
  `:elsewhere t`. A binding of a higher rank gets `:also` (the engine maps), which `drgnx-keys-apply` puts in the
  profile map's auxiliary keymap for each map's state (`docs/develop/key-layers.md`, "evil's states") and records in
  `drgnx-cmd-bound` — unless you bound the key for that state yourself (`<normal-state> C-p` in `drgnx-keys--yours`):
  then yours wins and is reported as your own binding, kept; leader or panel keys it beats are dropped and each named among the losers. In panels the leader and panel maps always win (they are above the panel's own map).
- **Commands.** `modal-leader` (Leader Menu) reads the leader's keys from any state: a transient map holding the
  leader's `SPC`, and `SPC` read again as if typed (`(no-record . 32)` in `unread-command-events`: in the command
  keys which-key reads, but not in a keyboard macro being recorded, which would replay `SPC SPC`), so which-key shows the `SPC` popup with the leader's labels (`+File`, the command titles).
  `panel-next` / `panel-previous` (Next / Previous Row, bound in the panel map) run the panel's own `<down>` /
  `<up>` binding, else `next-line` / `previous-line`, so a panel keeps its row movement.

## Choosing a modal stack (`drgnx-modal-choose.el`)

A key stack with a modal profile (Vim) needs its engine, and the engine's module is off until chosen.
`drgnx-modal-prepare LAYERS &optional INTERACTIVE` is what Keyboard Profile… and onboarding's Look and Keys call before
they switch, and it returns `ready` (no engine needed, or it is loaded, or it is installed and this process runs no modules: the CLI), `started`, `installed` (one
question, then `drgnx sync` as a job, then a start), `declined`, `pending` or `(fail REASON LOG)`. It turns the engine's
module on (`drgnx-modal-set-module`, which also turns every other engine module off for a stack without a modal profile;
the table is `drgnx-modal-engine-modules`) and asks only when INTERACTIVE and `(drgnx-guard-automatic-p)` is nil; anything
else records `:pending-layers` in keys.eld without asking and writes `keys-report.eld` (only when keys were applied in this
process). The question, the sync and the start run inside `unwind-protect`, so a quit or an error turns the module back off
unless it was on before. `drgnx-modal-apply-pending` runs at the end of `drgnx-init`, after `drgnx-keys-apply`, and
switches a pending stack whose engine has loaded (it never asks and catches its errors). The caller switches the keys only
on `ready`, `started` or `installed`, and saves the layers after the engine runs, so keys.eld never names a Vim stack
without evil. `drgnx-modal-engine-start-now` runs the module mid-session through `drgnx-modules--run-one`; going back to
another stack stops the engine but evil stays loaded until the restart (module teardown owns unloading).

## The Vim engine (`modules/editor/drgnx-evil.el`)

Module `editor/evil` (`:default 'off`, startup stage; packages `evil`, `evil-collection`). `drgnx-evil-setup` sets
`evil-want-keybinding` nil and binds `evil-want-C-u-scroll` to t for the `(require 'evil)` only (never a `setq`: the
settings layer would take it for the user's own), then `drgnx-evil--settings` applies the
module defaults with `drgnx-module-set`, through each option's setter as `setopt` does (`evil-undo-system` `undo-redo`,
`evil-search-module` `evil-search`, `evil-want-minibuffer` nil, `evil-mode-line-format` nil; the user's `setopt` in
config.el runs later and stays when the module is turned off), registers the engine with
`drgnx-modal-define-engine` and the command Toggle Modal Editing, and calls `drgnx-modal-sync-engine`. `drgnx-evil-start`
and `-stop` own what the engine adds (hooks, advice, variable watchers, saved variables): the stop takes it all out
again, except the `eval-after-load` entries (`multiple-cursors-core`, `term/xterm`, the initial state of a mode whose
library loads later), which stay and do nothing while the engine is off (each checks `drgnx-evil--active`), and
evil-collection's registrations, which only bind keys in evil's own maps (inactive without evil). A failing start
undoes what it did. When an engine's stop signals, `drgnx-modal-sync-engine` still clears every buffer's state and
the indicator. Turned off, the module's `:teardown` (`drgnx-evil--teardown`) stops the engine through
`drgnx-modal-undefine-engine` — the engine may have started after the setup, when a Vim stack was chosen, so the stop
undoes what its start did — and the module's record gives the options their old values back; evil stays loaded (it
cannot be unloaded), so its tests run in their own Emacs (`drgnx-test-run-isolated`, [harness.md](harness.md)).

- **States.** The core's `drgnx-modal-panel-modes` and `-form-modes` start in emacs state and `-input-modes` in insert
  state (`drgnx-evil--initial-states`, set again when the mode's library loads and when a list grows); every state
  entry hook calls `drgnx-evil--sync`, which passes the state to `drgnx-modal-set-state`.
- **Cursor and terminal.** `drgnx-evil--cursors-on` gives each state a shape from `drgnx-evil--cursor-vars`, never a colour,
  keeps a variable the user set, and panels keep their own cursor. On 31.1 `xterm-update-cursor` is `type` while the
  engine runs, also for terminal frames already live (`drgnx-evil--xterm`).
- **evil-collection and unimpaired.** Registered per mode when the mode's library loads (`drgnx-evil-collection-modes`,
  the flag `no-collection`); the unimpaired keys follow the engine; multiple cursors switch to emacs state through
  `drgnx-evil--mc-hooks`.
- **Insert-state keys.** `drgnx-evil--insert-bindings` is on only in the pure Vim stack (`drgnx-modal-sync-functions` calls
  `drgnx-evil--insert-for-layers`), through `evil-update-insert-state-bindings` (it does nothing when you set
  `evil-disable-insert-state-bindings`).
- **Ex commands and window keys.** `drgnx-evil-ex-routes` (`:w`, `:wa`, `:e`) are redefined with `evil-ex-define-cmd`, keeping
  evil's argument properties; evil's quit and split commands are `:around` advice (`drgnx-evil--advice-pairs`) that call
  evil's own when the workbench is off. In a buffer another program waits for, the quit advice ends the edit first
  (`drgnx-evil-ex--end-edit`): `with-editor-finish` / `-cancel` in a magit commit or rebase message, `server-edit` (or
  `server-buffer-done` for `:q!`) in an emacsclient buffer.
- **AI.** `drgnx-evil--ghost-inhibit` is on `drgnx-ai-ghost-inhibit-functions` (ghost text asks in insert and emacs state
  only) and `drgnx-evil--selection` is `drgnx-modal-selection-function` (the visual selection, a block widened to its lines).
- **Which-key.** The built-in which-key is turned on, with transient maps shown, while the engine runs, and put back at stop.
- **Order.** `drgnx-modal-order-alists` runs after the engine starts and on `evil-local-mode-hook`, because evil pushes its
  maps onto `emulation-mode-map-alists`.

Tests load the real evil from `DRGNX_MODAL_ELPA` and run in their own Emacs ([harness.md](harness.md)).
## The change bus (`wb/drgnx-signal.el`)

The bus is the subscription API for workbench edges (`drgnx-signal-subscribe`); window answers come from the
workbench state store ("The workbench state store", below). `drgnx-signal-editor-window` is the store's `drgnx-state-editor-window`: the
selected frame's MRU editor, per frame and right at once (when the store has none — the frame not observed yet, or
its editor deleted since — it observes the frame first). `drgnx-signal-editor-window-p` is true when
`drgnx-state-window-role` is `editor`: the role table decides, so a module's own strip defines its role
(tools/replace defines `bar`, the find bar, and quick help `quickhelp`, its terminal strip, in their setups). `drgnx-wb-show-in-editor` and the layouts choose the
editor with `drgnx-state-use-editor`.

`drgnx-signal-mode` listens to the raw buffer hooks, and on the store's `now` lane to `windows-changed`,
`editor-changed` and `selected-changed` (`drgnx-signal--store-events`); it emits deduplicated edges after an idle
delay (`drgnx-signal-delay`). There is one idle flush, `drgnx-signal--flush`, for the bus and the store: the store's
idle lane arms it too, and its timer (`signal-flush`) is cancelled only when both modes are off. It observes the
selected frame as `drgnx-state-sync` does, but without comparing the frame parameters the record copies (their
writers sync themselves; `frame-parameter` copies them all) and without copying the record, makes the store's waiting
idle calls (`drgnx-state--deliver-idle`), then compares the buffer state, which it keeps when nothing changed. The
bus's `post-command-hook` arms the flush after every command, so it runs at every pause in typing: a flush that finds
nothing changed allocates nothing (`drgnx-signal/a-quiet-flush-allocates-nothing`; it was 157 objects on a batch
frame, more on a graphical frame, whose parameter list is longer).

- `editor-changed` gets the *buffer* of the selected frame's MRU editor, only when it is not the one it sent last
  (`drgnx-signal--editor`): `C-x o` between two windows on one buffer is the store's `editor-changed`, not the bus's,
  so Explorer, Outline and Buffers react as before.
- `frame-changed` (data: the frame) follows the store's `selected-changed` when another frame became the selected
  one; only the store's hooks see a frame switch.
- `drgnx-signal-window-functions` (obsolete: subscribe to `windows-changed` on the `now` lane) run from the store's
  observation, before the frame is drawn, as they did from `window-buffer-change-functions`.

The bus no longer adds to `window-selection-change-functions` or `window-buffer-change-functions`. The flush reads
the buffer list only for what a hook said changed. `drgnx-signal--dirty` holds the parts to rebuild, and each part
has a named raw-hook function that sets it:

| Hook | Function | Sets |
|---|---|---|
| `buffer-list-update-hook` (a buffer made, killed, selected or renamed) | `drgnx-signal--set-dirty` | `set` |
| `first-change-hook`, `after-save-hook`, `after-revert-hook` | `drgnx-signal--modified-dirty` | `modified` |
| `after-save-hook` (`write-file` under the buffer's own name makes it a file buffer, with no rename) | `drgnx-signal--set-dirty` | `set` |
| `after-change-major-mode-hook` (`dired-mode` on an existing buffer; internal buffers are skipped) | `drgnx-signal--mode-changed` | `set` |
| `kill-buffer-hook` | `drgnx-signal--killed` | `set` and `modified` |
| `post-command-hook` | `drgnx-signal--post-command` | nothing, unless the current buffer's modified flag or name differs from the cached one |

`set` rebuilds `:set` and `:names` (and `:modified` with them, since the buffers changed); `modified` rebuilds
`:modified`. A part that is not dirty keeps its cached value, so a keystroke that changed no buffer costs the
post-command comparison and a flush that compares only the editor window and its point (a median of about 5 µs with 300
buffers, byte-compiled, against 479 µs when every flush scanned them). Undo back to the saved state and
`set-buffer-modified-p` run no hook, which is what the comparison is for; it covers the current buffer, and a buffer
that becomes current is compared with what the last flush saw of it (two `assq`, no buffer list). With the mode off
nothing says what changed, so a flush called directly (tests, the bench) rebuilds everything. The edges and what they
mean are unchanged. The hooks are added by the mode, so the mode owns them; a module that needs the bus turns the mode
on (see "Global modes are owned by the first module that turns them on" in the safety net above).

## Build (`drgnx-build.el`)

`bin/drgnx build` byte-compiles `core/`, `wb/`, `modules/` and `harness/` in place (`.elc` files are not tracked); with
native compilation available, Emacs then compiles them natively in the background as they load. The test files
(`test/`) are not compiled: they load into the runner, never alone, so they carry no declarations for what the
runner defines. Compiled drgnx is several
times faster and makes far less garbage. `install.sh` runs it; drgnx sets `load-prefer-newer`, so a stale `.elc`
never shadows newer source. The build must stay warning-free (`test/unit/build-test.el`).

Each file compiles in a fresh batch Emacs (`-Q`, `core/`, `wb/` and `harness/` on `load-path`), as the native compiler compiles
it when a session loads the `.elc`: in one shared Emacs, a library an earlier file's compile loaded (`project`, `cl-macs`,
another drgnx file) hid a missing `declare-function` or `require`, and the native compiler's warning then opened
`*Warnings*` in the user's frame. `drgnx-build-jobs` files compile at once: one per 150 MiB of `MemAvailable` beyond
1 GiB kept free, at most the processor count (`DRGNX_BUILD_JOBS` sets it); a file that takes more than
`drgnx-build-file-timeout` (120 s) is an error. A file's result is read when its process's sentinel has run (Emacs
runs it only after reading what the process left in its pipe), never when `process-status` first says `exit`: under
load that came before the output, and a finished compile looked like one that ended without a result. The whole build takes about as long as the single-Emacs one did (3 s
on 16 cores). Warnings are printed, and the build test fails on any; `bin/drgnx build` exits 1 only on errors, so a
warning a newer Emacs adds never stops an install or an update.

**Trampolines.** After a build without errors, `drgnx-build-trampolines` compiles the native trampolines of the
primitives drgnx advises or `cl-letf`s, so the first start after an install or `drgnx update` (a new Nidhogg
invalidates them all) does not wait for gcc inside a command. The list is a static scan
(`drgnx-build-advised-primitives`) of `core/`, `modules/` and `wb/` for `advice-add`, `drgnx-module-advice` and
`(symbol-function 'NAME)`, plus the two lists advised in a loop (`drgnx-guard-prompt-functions`,
`drgnx-sandbox-vc--advised`), kept to C primitives. They go to the first writable directory of
`native-comp-eln-load-path` (`DRGNX_TEST_ELN_DIR` first when a test run gives one: tests never write the user's
cache); one that fails to compile is skipped, and Emacs compiles it when it is first advised, as before. Without native
compilation the step does nothing.

## The Emacs `bin/drgnx` runs in

The shell function `emacs_bin` picks the one Emacs every subcommand uses: `$DRGNX_EMACS`, else the first line of
the data dir's `emacs` (`$DRGNX_DATA_DIR/emacs`, default `~/.local/share/drgnx/emacs`, written by `install.sh`'s
`remember_emacs`) when it names an executable file, then the same of `$DRGNX_CONFIG_DIR/emacs` (where older
installs wrote it), else `nidhogg` when PATH has one, else an error naming `install.sh` (never a bare `emacs`). `(drgnx-paths-recorded-emacs)` is the same record rule in Lisp (the harness's `drgnx-ui-emacs-bin` uses it). The files are read as paths, never evaluated. A new subcommand calls
`"$(emacs_bin)"`, never a bare `emacs`. All of them run with `load-prefer-newer`, so a stale `.elc` after a pull
never prints before the output. `emacsclient_bin` is that Emacs's `emacsclient` (beside it, or in an Emacs.app's
`Contents/MacOS/bin/`; else PATH's) — what `drgnx open` and `drgnx PATH` talk to the daemon with
([opening.md](../guide/opening.md)). `test --install` limits each image to an hour with `timeout`, else `gtimeout`.
`test/unit/bin-test.el` covers it with fake Emacs scripts.

## TOML (`drgnx-toml.el`)

A minimal reader and a writer that changes one table only, for config files drgnx edits but does not own (the
agent settings pages use it on Codex's `config.toml`).

| Function | Does |
| --- | --- |
| `drgnx-toml-parse STRING` | The whole file as an alist in file order: tables are alists, arrays vectors (arrays of tables are vectors of alists), `t` / `:false`, numbers, strings; a date or time is `(:date . "TEXT")` and is written back bare. Comments, bare/quoted/dotted keys, `[a.b]`, `[[a.b]]`, basic/literal/multi-line strings, inline tables and multi-line arrays are read. A syntax error signals `drgnx-toml-error` with data `(LINE MESSAGE)`. |
| `drgnx-toml-table-region STRING PATH` | `(BEG . END)` (0-based) of `[PATH]` and its sub-tables (`[PATH.x]`), up to the last key line; blank lines and comments after it belong to what follows. nil when absent. |
| `drgnx-toml-set-table STRING PATH ALIST` | STRING with that region replaced by fresh text (nested alists as inline tables), added at the end when absent (after a blank line), removed when ALIST is nil. |
| `drgnx-toml-set-array-entry STRING PATH PRED ALIST` | The same for the first `[[PATH]]` entry PRED (called with the entry as an alist) accepts; appended when none is. |
| `drgnx-toml-encode-value VALUE` | One value as TOML text. |

Every byte outside the changed region stays as it was: comments, order, unknown keys, spacing, line ends, a leading
byte order mark. New text uses the file's own line end (CRLF when its first line ends that way). PATH is a
list of keys, so dotted and quoted names (`("projects" "/p")`) work. A table that is defined some other way than by
its own header (dotted keys in a parent table, an inline table, an array of tables, a header split into
pieces, or a parent of an array of tables, which would become an inline array) is read but never written: the writer signals `drgnx-toml-error` with the line, so a caller reports it
and writes nothing. Text drgnx writes is re-encoded (comments inside the replaced table go), which is why callers keep one backup per write.

## Agent settings model (`drgnx-agent-config.el`)

What the settings pages of Claude Code, Codex, Gemini and Kimi Code share; each agent's own file (later tasks)
implements the three generic functions. Tests use `test/fixtures/agent-config-fixture.el` (`drgnx-agent-config-test-env`:
temp agent homes and HOME, a temp project, fake `claude`/`codex`/`kimi` scripts that log their argv); a test never
reads the user's real agent homes.

An item is a plist `(:kind :section mcp|hook|skill :name :from user|project|local|plugin|extension|system|legacy :file
:line :spec :enabled :readonly :problem)`; `:spec` is `(:type :command :args :env :url :headers)` for an MCP server
(`:env`, `:headers` alists), `(:event :matcher :command :timeout)` for a hook, `(:dir :description)` for a skill.

| Function | Does |
| --- | --- |
| `drgnx-agent-config-kinds`, `-title KIND` | `(claude codex gemini kimi)`; "Claude Code", "Codex", "Gemini", "Kimi Code". |
| `drgnx-agent-config-vendor-env` | The vendor keys and switches nothing drgnx starts for an agent inherits: what MCP Test and Hook Test unset (drgnx-agent-check.el). |
| `-home KIND` | The agent's user directory (trailing slash): `$CLAUDE_CONFIG_DIR` / `~/.claude`, `$CODEX_HOME` / `~/.codex`, `$GEMINI_CLI_HOME/.gemini` (gemini 0.64 replaces its home directory with that variable) / `~/.gemini`, `$KIMI_CODE_HOME` / `~/.kimi-code`. An empty variable counts as unset. |
| `-read KIND ROOT`, `-scopes KIND SECTION ROOT`, `-write KIND OP ITEM SCOPE ROOT CALLBACK` | Generic functions (`cl-defgeneric`, `eql` specializers on KIND) each agent file implements: everything configured as `(:rules :items :problems :routes :notes)`; where an add may go, `((SCOPE LABEL FILE)…)`; add/edit/remove/toggle with a callback getting `(:ok t :note S)` or `(:error S)`. |
| `-json-read FILE` | `(:value V :indent N)`: objects are alists with symbol keys in file order, arrays vectors, `:null`, `:false`. A missing or blank file is `(:value nil :indent 2)`; one that does not parse signals `drgnx-agent-config-unreadable` with `(FILE LINE MESSAGE)` (a trailing comma names the comma's line). |
| `-json-write FILE VALUE INDENT [EXPECT]` | Key order as in VALUE, INDENT spaces, a final newline; through `-write-text`, with the file's and the new text's JSON parse as checks. Unreadable files are never written. A VALUE that is not JSON is an error naming its place and type (`Not a JSON value at mcpServers.x.args (a list, expected a vector)`), never its content. |
| `-write-text FILE TEXT CHECK [VERIFY [EXPECT]]` | EXPECT (the text, or the modification time, seen when the caller read FILE): a FILE that differs now signals `drgnx-agent-config-changed` and nothing is touched (Claude Code rewrites `~/.claude.json` often). CHECK (called with FILE's current text) must not signal, else nothing is touched; VERIFY the same with TEXT. TEXT equal to what FILE holds is not written and the backup stays. Then FILE is copied to `FILE.drgnx-bak` (exactly one backup, 0600 whatever FILE's modes: it holds the secrets of before; its temp file is owner-only before the rename), TEXT goes through `drgnx-file-write-text` (a temp file next to FILE, renamed over it) with FILE's modes (0600 for a new file). A symlink is written through; directories it has to make get 0700. The TOML writes use it too. |
| `-secrets SPEC`, `-mask-text TEXT SECRETS` | Every env and header value, and the value of any key matching token, secret, key, password or authorization (case-insensitive; every string inside a list or object under such a key), longer than 3 characters. Also, in `:args`, `:url`, a hook's `:command` and every other string, only the secret part of: `NAME=VALUE` / `--flag=VALUE` with a secret-ish name, `Bearer`/`Basic`/`Token` values, `Authorization:` values, URL userinfo and secret-ish query parameters, well-known token shapes (`sk-`, `ghp_`, `github_pat_`, `xox?-`, `AKIA`, `AIza`, JWTs), the argument after a secret-ish flag, `-p`, `-H`/`--header` and `-e`/`--env`, and 24+ character `:url` path segments. `-mask-text` replaces each by `••••` and keeps the context. |
| `-cheap-status ITEM [ROOT]` | `(ok . DETAIL)`, `missing-command`, `no-url` or `unreadable`, from files and `exec-path` only: nothing is run. A relative command with a slash is the spec's `cwd`'s (relative to ROOT), else ROOT's, else `~/`'s, never `default-directory`'s. The detail is masked like any text shown (a URL keeps its host and path, not its secrets). |
| `-save-backup FILE`, `-json-read-text FILE TEXT` | The one-backup copy used by `-write-text` (public: a CLI write takes its own backup first); `-json-read` for a text already read. |
| `-json-keystr`, `-json-str`, `-json-alist-p`, `-json-cell OBJ KEY`, `-json-get OBJ KEY…`, `-json-set OBJ KEYS VALUE`, `-json-del OBJ KEYS`, `-json-strings`, `-json-string-alist`, `-json-pairs` | Taking apart and changing a parsed JSON object (a path is a list of key strings): a set member keeps its place and a new one goes last; `-json-pairs` turns `(("NAME" . "value")…)` into an object, refusing a value that is not text. Shared by all four agent files. |
| `-json-modify FILE FUNCTION` | Replace the JSON object in FILE with `(FUNCTION VALUE)`: one read, the write refused when FILE changed since, tried once more with the new content, a second refusal signals `drgnx-agent-config-changed`. |
| `-hook-matcher= GROUP MATCHER`, `-error-text ERR ITEM` | A JSON hook group has the matcher (nil and `""` are the same); the message for a failed write: where and why, never the item's data. |
| `-skills-in DIR FROM KIND`, `-new-skill DIR NAME DESCRIPTION` | Items for `DIR/*/SKILL.md` (name and description from the front matter); creates a skill, refusing an existing name. |

JSON that is tab-indented is re-written with 2 spaces; arrays are always written one entry per line.

## Claude Code's settings (`drgnx-agent-config-claude.el`)

The `claude` methods of the three generic functions, and `drgnx-agent-config-claude-routes`. Read: the files below;
write: only the entry that changed, with one backup next to the file. Credential files are never opened; no key is
looked up.
`drgnx-agent-config-claude-hook-events`: Claude Code's hook events, offered by the settings page (other names may be typed).

| What | Where |
| --- | --- |
| User MCP servers | `mcpServers` in `(drgnx-agent-config-claude-json-file)`: `$CLAUDE_CONFIG_DIR/.claude.json` when the variable is set, else `~/.claude.json` (not inside `~/.claude`). |
| Local MCP servers | `projects[ROOT].mcpServers` in the same file (ROOT without the trailing slash). |
| Project MCP servers | `ROOT/.mcp.json`. |
| Read only | The enabled plugins' servers (`plugin:PLUGIN:SERVER`), skills and `managed-mcp.json`; hooks of the managed settings (`managed-settings.json`, `managed-settings.d/*.json` in `/etc/claude-code`, `/Library/Application Support/ClaudeCode` on macOS). Plugins come from `plugins/installed_plugins.json` and `enabledPlugins`. |
| Hooks | `hooks` of `HOME/settings.json` (user), `ROOT/.claude/settings.json` (project), `ROOT/.claude/settings.local.json` (local). |
| Skills | `HOME/skills`, `ROOT/.claude/skills`; on or off by `skillOverrides` (`"off"`; absent is on; `name-only` and `user-invocable-only` still count as on). |
| Rules | `HOME/CLAUDE.md`, `ROOT/CLAUDE.md`, `ROOT/.claude/CLAUDE.md` when present. |

How a write goes (`-write 'claude OP ITEM SCOPE ROOT CALLBACK`; for an edit ITEM carries `:replaces`, the item it replaces):

- **User and local MCP servers** run `claude mcp add-json NAME JSON --scope S` / `claude mcp remove NAME --scope S` in ROOT
  (asynchronous, 20 s each; an edit is a remove, then an add; a backup of `.claude.json` is taken first). A server whose
  `drgnx-agent-config-secrets` is not empty never goes on a command line: `-merge-entry` re-reads the file, merges the one
  entry and writes it directly, and the note says to restart running Claude sessions. Claude Code rewrites the file every
  few seconds: each direct write passes what it read as EXPECT, so a file that changed is read again and the entry merged
  again, once; a second change is reported ("changed by another program") and nothing is written.
- **`.mcp.json`, hooks and `skillOverrides`** are edited directly (key order and indent kept). Switching a skill off
  writes `"off"` into the user's settings (a project skill: the project-local settings, private); switching it on removes
  an `"off"` from every settings file that has one.
- An edit keeps the members of an entry drgnx does not edit (an MCP server's `oauth` or `headersHelper`, a hook's
  `statusMessage` or `async`): they are merged into the existing object. An MCP entry that has such members is edited
  directly, not through the CLI, so nothing is dropped. If an edit's `remove` worked and its `add-json` failed, the old
  entry is put back by a direct write ("the change failed; the previous entry was put back"); only if that fails too does
  the message point to the backup, which the next command line write then leaves alone until the name is written again.
  The backup is taken only when `claude` will run.
- Switching a skill on removes the `"off"` from the settings files that make it off (local, then project, then user, up
  to the first other value) and names them; every file is parsed before one is written. Switching it off warns when a
  higher-priority file sets another value.
- A server name is letters, digits, `.`, `-` and `_` and cannot start with `-` or `.` (it is a command-line argument);
  other names (spaces) are a drgnx limit: edit them in Claude Code.
- Errors name the file and line, never the entry's data (values are masked with `-secrets` besides).

`(drgnx-agent-config-claude-routes ROOT)` lists one route per Claude Code profile (command `claude-agent-acp`) with its
billing, derived from the provider and not from the profile's name: no `:ai` is the subscription; the OpenRouter
provider `openrouter`; a loopback URL `local`; any other provider (a `:key-env`) `per-token`, the vendor being the
provider's name. `:key-where` names the variable and the keyring host. An `env` entry of a settings file that sets
`ANTHROPIC_BASE_URL`, `ANTHROPIC_MODEL`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`, `ANTHROPIC_SMALL_FAST_MODEL` or
`ANTHROPIC_DEFAULT_*_MODEL` is a note ("overrides every profile's route"), by file and name, never the value.

## Kimi Code's settings (`drgnx-agent-config-kimi.el`)

The `kimi` methods of the three generic functions (checked against kimi-code 2.2.0). Read: the files below; write: only
the entry that changed, with one backup next to the file. `HOME/credentials/` is never opened and no key is looked up.
The route is one: Kimi Code's own login (`kimi login`), billing `subscription`.

| What | Where |
| --- | --- |
| Home | `(drgnx-agent-config-home 'kimi)`: `$KIMI_CODE_HOME` (unset or empty: `~/.kimi-code`). |
| User / project MCP servers | `mcpServers` of `HOME/mcp.json` and `ROOT/.kimi-code/mcp.json`. An entry has `command` (stdio) or `url` (http; `transport` "sse" is written for sse); `enabled` false is off; `bearerTokenEnvVar` names a variable. |
| Read only | `ROOT/.mcp.json` (Kimi Code reads it too; Claude Code's page edits it), the enabled plugins' servers (`plugin-ID:SERVER`), hooks and skills (`HOME/plugins/installed.json`, each root's `kimi.plugin.json` or `.kimi-plugin/plugin.json`), and the old kimi-cli's `~/.kimi` (`mcp.json`, `config.toml` hooks, `skills/`) under `:from legacy` with the note "the old kimi-cli's config: kimi-code migrates from it; drgnx does not edit it". |
| Hooks | `[[hooks]]` tables (`event`, `matcher`, `command`, `timeout` 1 to 600) in `HOME/config.toml`, user scope only. Hooks written some other way (an inline `hooks = [...]`) are read only, with `:reason` naming the line. |
| Skills | `HOME/skills`, `~/.agents/skills`, `ROOT/.kimi-code/skills`, `ROOT/.agents/skills`. The format has no off switch: a skill is always on and a toggle is refused. |
| Rules | `HOME/AGENTS.md`, `ROOT/.kimi-code/AGENTS.md`, `ROOT/AGENTS.md` when present. |

Writes are synchronous (the callback runs at once). An MCP edit merges the modelled members (`transport`, `command`,
`args`, `env`, `cwd`, `url`, `headers`, `bearerTokenEnvVar`) into the entry that is there and keeps every other member
(`enabled`, timeouts, `auth`, tool lists, ...); a rename keeps the entry's place. A hook edit does the same for its
table. Each write re-reads the file just before and passes what it read as EXPECT, so a file changed meanwhile is read
again, once; a second change is reported and nothing is written. A file that does not parse is reported with its line
and never written. Errors never show the entry's data. The hook events are the 16 `config.toml` accepts; any other
makes Kimi Code reject the whole file, so drgnx refuses it.

## Codex's settings (`drgnx-agent-config-codex.el`)

The `codex` methods of the three generic functions, `drgnx-agent-config-codex-trusted-p`, `-routes`, `-openrouter-snippet`
and `-add-openrouter`. Formats checked against codex 0.163.0. Credential files (`auth.json`) are never opened.
`drgnx-agent-config-codex-hook-events`: Codex's hook events, offered by the settings page (other names may be typed).
A config.toml that does not parse is a problem "not valid TOML" with its line, never the parser's text (it quotes the file).

| What | Where |
| --- | --- |
| User settings | `CODEX_HOME/config.toml` (`$CODEX_HOME`, else `~/.codex`). |
| Project settings | `ROOT/.codex/config.toml` and `ROOT/.codex/hooks.json`, read only when `(drgnx-agent-config-codex-trusted-p ROOT)`: the user's config has `[projects."ROOT"]` with `trust_level = "trusted"` for ROOT or its repository root. Otherwise they are still read and shown: each item carries `:inactive "Codex ignores it until the project is trusted"` and `:notes` names the file, because trust gates the effect, not the display (drgnx matches ROOT, its real path and the nearest folder with a `.git`; a git worktree has a `.git` of its own, so only its own path counts here, and whether Codex also honours the main checkout's entry is not verified). |
| MCP servers | `[mcp_servers.NAME]`: `command`/`args`/`env` (stdio), `url`/`bearer_token_env_var`/`http_headers`/`env_http_headers` (streamable HTTP; no `sse`), `enabled`. `:headers` holds the literal `http_headers` values (secrets, masked); `env_http_headers` give `:env-headers` (header names) and `:env-header-vars` (the variable names, same order): names are not secrets, so the page shows them as "from $NAME" unmasked. A value there that cannot be a variable name is also put in `:headers`, so it is masked. |
| Hooks | `hooks.json` of the Codex home and of ROOT/.codex (editable, shaped like Claude Code's); inline `[[hooks.EVENT]]` in a config.toml are shown read-only with a note to edit hooks.json. |
| Skills | `~/.agents/skills`, `ROOT/.agents/skills`; off by a `[[skills.config]]` entry (`path` of the skill's `SKILL.md` or directory, `enabled = false`) in the user's config.toml (the state is read from the user's config only, not from a project's). |
| Rules | `CODEX_HOME/AGENTS.md`, `ROOT/AGENTS.md`. |

Writing: a TOML write parses the file first (one that does not parse, or has a duplicate table, is never written), builds
the new text with `drgnx-toml-set-table` / `-set-array-entry` (nothing outside the changed table moves; comments inside
a replaced table do not survive: the backup has them), checks it parses, and goes through `-write-text` with what it read
as EXPECT (one retry when Codex changed the file meanwhile). A server table is rebuilt from the existing one with only the
modelled keys replaced, so `startup_timeout_sec`, `enabled_tools` and other keys stay; a rename is one write. A hook edit
keeps the hook object's other members (`statusMessage`, `async`) and its group's. Toggling an MCP server changes only its `enabled` key in the text (a word swapped or one line added under the header; comments and value forms stay; a table that is not shaped so is rebuilt);
toggling a skill adds, changes or removes its `[[skills.config]]` entry (an entry with other keys only has `enabled`
changed). A project write in an untrusted project works and says Codex ignores it until the project is trusted.

Routes: `(:profile "codex" ... :billing subscription)`, "its own CLI with your ChatGPT login", then one per
`[profiles.NAME]` whose `model_provider` is OpenRouter (the id `openrouter` or a `base_url` on openrouter.ai) with
`:billing openrouter` and `:launch "codex --profile NAME"`. `(drgnx-agent-config-codex-add-openrouter MODEL)` writes
`[model_providers.openrouter]` (`name`, `base_url = "https://openrouter.ai/api/v1"`, `env_key = "OPENROUTER_API_KEY"`,
`wire_api = "responses"`: 0.163 refuses `chat`) and `[profiles.openrouter]` (`model_provider`, `model`) into the user's
config.toml, keeping other keys of those two tables (a `base_url` or `env_key` that differs from OpenRouter's is the user's: kept, and the note says so; only `wire_api = "chat"` is changed); the default stays the ChatGPT login. `-openrouter-snippet MODEL` is
the same two tables as text to paste.

## Gemini CLI's settings (`drgnx-agent-config-gemini.el`)

The `gemini` methods of the three generic functions, and `drgnx-agent-config-gemini-routes` (one route: Gemini's own CLI
with a Google login, `subscription`; the login is never read). Checked against gemini 0.64.0. It uses the shared JSON
helpers of `drgnx-agent-config.el`; only its comment-refusing `drgnx-agent-config-gemini--modify` is its own.

| What | Where |
| --- | --- |
| User / project settings | `HOME/settings.json` (HOME is `.gemini` under `$GEMINI_CLI_HOME`, else `~/.gemini`), `ROOT/.gemini/settings.json`. |
| System (read only) | `$GEMINI_CLI_SYSTEM_SETTINGS_PATH` else `/etc/gemini-cli/settings.json` (macOS: `/Library/Application Support/GeminiCli`), and `system-defaults.json` (`$GEMINI_CLI_SYSTEM_DEFAULTS_PATH`). |
| MCP servers | `mcpServers`. In 0.64.0 `url` plus `type` http or sse is current, `url` alone is Streamable HTTP (the docs say SSE), `httpUrl` is deprecated: read as http, never written. Edits write `url` + `type`. |
| Hooks | `hooks.EVENT[]` = `{matcher, sequential, hooks: [{type, command, name, timeout}]}`; `:timeout` is in milliseconds (`:timeout-unit ms` in the spec). Off by `name` (else the command) in `hooksConfig.disabled`. |
| Skills | `HOME/skills`, `$GEMINI_CLI_HOME-or-~/.agents/skills`, `ROOT/.gemini/skills`, `ROOT/.agents/skills`, extensions' `skills/` (read only). Off by name in `skills.disabled`, the union of all settings files. |
| Extensions | `HOME/extensions/*/gemini-extension.json` (`mcpServers` as `extension:NAME:SERVER`) and `hooks/hooks.json`, read only. On unless `extensions/extension-enablement.json` has a rule for NAME that matches the project (last wins, `!` disables). |
| Rules | `GEMINI.md`, or the names in `context.fileName`, in HOME and ROOT. |

Gemini reads its settings files with comments (JSONC) and keeps them when it writes; drgnx cannot. A file with comments is
read (comments ignored, line numbers kept), its items are read-only, a note says why, and it is never written. A write
changes only the modelled members of one entry (`command`, `args`, `env`, `url`, `httpUrl`, `type`, `headers`; a hook's
`type`, `command`, `timeout`) and keeps every other member in place (`cwd`, `trust`, `includeTools`, unknown keys); it passes
what it read as EXPECT, so a file changed meanwhile is refused. Switching a skill off adds its name to `skills.disabled` of the
user's settings (or the chosen file); switching it on removes it from every writable file that lists it (the project's
file is shared with the team, and the note says so). All those files are checked first (parse, no comments, not listed by the
system settings) and nothing is written if one fails; a later failed write puts the earlier files back and says so. An edit of an
http server that has `httpUrl` keeps `httpUrl` (older Gemini CLIs). Hooks and MCP servers cannot be switched off here. A new server name is letters, digits, `-`
and `.` (Gemini's policy rules misread an underscore).

## MCP Test and Hook Test (`drgnx-agent-check.el`)

The two checks of the agent settings pages. Both run the user's configured command, so they run only from a command
(Test, Test all), never from a timer, hook or sentinel, and never in the editing Emacs. Tests use the mock server in
`test/fixtures/mock-mcp.el` only (stdio modes `ok`, `hang`, `crash`, `flood`, `echo-env`, `fork-child` as
`emacs --batch -Q -l mock-mcp.el -f drgnx-mock-mcp-main MODE MARKER`, plus `error` and `oom`; an HTTP one,
`drgnx-mock-mcp-http-start MODE` with `ok`, `needs-login`, `hang`, `error-body`, `echo-path` and `legacy-sse`, served by
the test Emacs); never the user's servers, hooks or agent homes. The tests run with `DRGNX_JOBS_LAUNCHER=detached`, so
they never create a scope in the user's systemd manager. A check that ends starts `systemctl` to clear its scope and does
not wait for it; the tests' fake `systemctl` logs into the fixture's temp folder, so the fixture's teardown
(`drgnx-agent-check-test-env`) waits until every such call has ended before it deletes the folder.

| Function | Does |
| --- | --- |
| `drgnx-agent-check-timeout` | 20 seconds for an MCP Test. |
| `(drgnx-agent-check-mcp ITEM ROOT CALLBACK)` | Starts a batch Emacs (`emacs --batch -Q -L core -l drgnx-agent-check -f drgnx-agent-check-main`) inside `systemd-run --user --scope -p MemoryMax=512M -p MemorySwapMax=0` when `(drgnx-agent-check--launcher)` is `systemd`, and returns its process. The server's spec (command, args, environment, URL, headers, the secrets to hide) is one line of JSON on that Emacs's stdin: never a command line, never a file. CALLBACK gets `(:status ok\|failed\|needs-login\|timeout :tools NAMES :error STRING :stderr STRING :time FLOAT)`, masked. `${VAR}` and `${VAR:-default}` are expanded for Claude Code and Gemini, as those agents do, and the expanded values are masked too. |
| `drgnx-agent-check-main` | Child side. stdio: starts the server in ROOT with its environment, sends `initialize` (MCP revision 2025-06-18), `notifications/initialized` and `tools/list` (every page), ends the server's whole tree (descendants, its group and session) at the end. HTTP (`http` and `sse` items; Streamable HTTP only): POSTs the same, keeps the `Mcp-Session-Id` and `MCP-Protocol-Version`, reads JSON or SSE answers (an SSE stream the server leaves open is fine). A 401 with `WWW-Authenticate` is `needs-login`, and `:error` says how to log in (`drgnx-agent-check-login-hint`: Claude `/mcp`, Codex `codex mcp login NAME`, Gemini `/mcp auth NAME`). Limits: the timeout; 256 KB of output that is not JSON-RPC (a flood); 4 MB for one message or answer; stderr 8 KB. This Emacs ends the child (and everything under it) 5 seconds after the timeout if it did not. A TLS certificate that cannot be verified is refused (the child cannot ask), so a server with a self-signed certificate fails with a message saying so. A connection that never completes is ended by the 5-second backstop above. |
| `(drgnx-agent-check-hook ITEM ROOT CALLBACK)` | Runs the hook's command with `sh -c` in ROOT (in the same memory cap), the sample event as JSON on stdin, for the hook's timeout (Gemini's is milliseconds) or 60 seconds. The command travels in the environment (`DRGNX_HOOK_COMMAND`, unset before it runs), not on a command line. CALLBACK gets `(:exit N :stdout S :stderr S :time F)`, masked, 16 KB each; a hook that ran out of time has `:exit nil :timeout t`; one that could not start has `:exit nil :error S`. |
| `(drgnx-agent-check-sample-event KIND EVENT ROOT)` | The event as an alist. Claude Code and Kimi Code: `session_id`, `transcript_path`, `cwd`, `hook_event_name` and per event `tool_name` `Bash` with `tool_input` `{"command": "echo drgnx-hook-test"}` (and `tool_response`, `prompt`, `source`, `trigger`, … as the event has them). Codex: the same plus `model` and `turn_id`. Gemini: its own events (`BeforeTool` with `run_shell_command`, `BeforeAgent` with `prompt`, …) and `timestamp`. The Codex and Gemini fields are the builder's table from their documentation, not checked against a running agent. |
| `(drgnx-agent-check-remember ITEM RESULT)`, `(drgnx-agent-check-last ITEM)` | The last result per `(KIND SECTION NAME FILE)` in `(drgnx-state-dir)/agent-checks.eld` (0600), masked, with `:at` (the time). Each write keeps the newest 300 (by `:at`), drops results whose local FILE is gone, then drops the oldest while the printed file would pass `drgnx-file-max-bytes` (`drgnx-agent-check--fit`; the newest always stays), so the reader's cap never makes the file unreadable. |
| `(drgnx-agent-check-results)` | Every remembered result in one read, `((KIND SECTION NAME FILE) . RESULT)…` (the settings page reads it once per drawing). |

Ending a check: the child Emacs and the scope it runs in are named (`systemd-run --scope --unit=drgnx-check-PID-N`); at
the timeout this Emacs runs `systemctl --user kill --signal=KILL` on the scope as an asynchronous process, so the editing
Emacs does not stop (11 ms longest stall measured). The scope name has a random part. The kill is started from the
temp directory (a timer runs in any buffer, whose directory may be gone); if `systemctl` cannot be started or fails the
tree is ended instead; 3 seconds after the timeout the check is over whatever happened (tree ended, a hanging `systemctl`
deleted, the callback called once). A check that ends normally also asks systemd to clear its scope and ignores the answer. Where there is no systemd (or `systemctl` fails) it ends the process
tree: parent, group and session links are read from `/proc/PID/stat` (45 ms for 640 processes; `process-attributes`
needs 320 ms), the tree is stopped, found again until it does not change, then killed. The child ends its server the same way.

Secrets: every string a check hands back is masked, in the members `:error`, `:stderr`, `:stdout` and `:tools` (not the
status, the time or the exit code), with the item's secrets (`drgnx-agent-config-secrets`); the values `${VAR}` (and
Gemini's `$VAR`) were replaced by; the variables a spec names for a bearer token or a header (Codex `bearer_token_env_var`
and `env_http_headers`, Kimi `bearerTokenEnvVar`, sent as `Authorization: Bearer VALUE` and the named headers when set);
and this Emacs's own secret-looking environment, because a server may print its environment: a name with token, secret,
key, password, passwd, authorization, cred, cookie, dsn or pat in it always, a name with only pass, auth or session in it
unless it is `XDG_SESSION_TYPE`, `XDG_SESSION_CLASS`, `XDG_SESSION_ID`, `XDG_SESSION_DESKTOP`, `XDG_SESSION_PATH`,
`DESKTOP_SESSION`, `GDMSESSION`, `SESSION_MANAGER`, `DBUS_SESSION_BUS_ADDRESS`, `XAUTHORITY`, `ICEAUTHORITY`,
`SSH_AUTH_SOCK` or has askpass in it (`drgnx-agent-check--not-secret-names`), and the userinfo of URL values. In a
server's own configuration the names with pass, auth or session count too. Each secret
is also hidden percent-encoded, percent-decoded, JSON-escaped and cleaned (so a secret with a carriage return still matches). Overlapping matches are one range
(`drgnx-agent-config-mask-text`). A short value (4 to 7 characters) with a plain name (`MODE=prod`) is hidden in errors
and stderr but not in tool names. Output is cleaned first (escape sequences, control characters, bytes that are not UTF-8),
then masked, then cut to its limit, so a secret is never split by an escape or cut in two. An HTTP error body is masked
before its first 200 characters are shown, and a JSON-RPC error is cut to 500. A project on a remote host (TRAMP) is
refused. A signal 9 is said to be the memory cap only when the check runs in a scope. Hooks get `CLAUDE_PROJECT_DIR` (Claude Code, Kimi Code, Gemini) and `GEMINI_PROJECT_DIR` (Gemini). An unset
`${VAR}` with no default is passed as written and named in the result (`:unset`, and in `:error` when the check failed).
The only file written is `agent-checks.eld`; the child Emacs writes nothing.

## Doctor (`drgnx-doctor.el`)

`bin/drgnx doctor [--json] [--dev]` asks the Emacs drgnx will use (see above) whether this
machine is ready, and gives a fix for anything that is not:

```
OK    emacs-version        Nidhogg 31.1-nidhogg.1 (GNU Emacs 31.1)   (stock GNU Emacs, or older than 31.1: FAIL; older than install.sh's NIDHOGG_VERSION: WARN)
OK    fedora-release       Fedora 45   (Fedora 44 or older: FAIL, upgrade to 45; other systems: no row)
OK    native-compilation   native compilation works   (built without it, or libgccjit broken: FAIL)
OK    tree-sitter          tree-sitter available
OK    gui                  graphical build (pgtk)     (terminal-only: OK, with a note)
OK    security             Emacs 31.1 has 3 known issues, fixed in 31.2: CVE-2026-108976, … ; drgnx's guards are on
OK    git                  git found
```

`security` lists the CVEs that apply to this Emacs version (`drgnx-doctor-security-issues`: below each issue's fixed-in
version, with a "partly fixed" note from the version that closes some ways in; an issue's optional last element is the
first Nidhogg release that backports its fix, compared with the `:nidhogg` fact) and reads the guards from the
`:trust-guards` fact, `drgnx-trust-guards-status`. In a batch doctor (a bare Emacs where drgnx's startup has not run)
the fact gatherer switches `drgnx-trust-mode` on, reads the status and switches it off again, so the answer is about the
guards drgnx's startup installs (Flymake's check, added when Flymake loads, is then marked "not verified in a batch
check"). When the mode is already on, when startup ran (its commands are registered) or inside a session, it reads the
mode as it is: a mode that was turned off is reported off, with a WARN. OK while every guard is on, WARN naming
each guard that is off (and when the guards cannot be read); facts without `:trust-guards` are judged by version alone.

`config-files` (group drgnx) is the fact `:config-files`, a fresh `drgnx-config-read` of every defined file that is not a
project's (after requiring `drgnx-doctor-config-features`). FAIL names each mistake as "FILE line L: TEXT" (the file's
last good copy is in use meanwhile); WARN for a file a newer drgnx wrote; INFO for unknown keys ("a newer drgnx, or a
typo?") and for a file in an older format; otherwise OK, "N files read". The doctor reads and never writes. See
[files.md](../guide/files.md). `custom-file` (group drgnx) is the fact `:custom-file` (`drgnx-settings-tidy-facts`):
always INFO, custom.el's size, entries and dormant entries (variables nothing defines), with Settings: Tidy custom.el
as the fix when there are dormant ones; no row when custom.el is missing ([settings.md](settings.md), Task 30).
`checkout-clean` (group drgnx) is the fact `:checkout-init`: `git -C CHECKOUT status
--porcelain -- init/` (`GIT_OPTIONAL_LOCKS=0`, bounded at 5 s). A change there is a WARN, because install.sh's update needs
`init/` unchanged; the fix is to move it to `config.el` or `custom.el` in the config folder and `git checkout -- init/`.
Without a `.git` (not a checkout) the check is absent. `config-dir` (group drgnx) is the fact `:config-dir`, `(:dir
(drgnx-user-dir) :moved (drgnx-paths-config-moved-p))`: WARN while the old `~/.config/drgnx` is used in place of
`$XDG_CONFIG_HOME/drgnx`, with the fix "move ~/.config/drgnx to …"; also WARN, one line per variable, while a path
variable is set to a value that does not count (`:ignored`, `(drgnx-paths-ignored)`: "ignored: not an absolute path:
VAR=VALUE; drgnx uses DIR"); otherwise OK, naming the folder. Hints name the
config folder in use, `(abbreviate-file-name (drgnx-user-dir))`, never a literal `~/.config/drgnx`.

Native compilation is checked by actually compiling a function, not only by asking whether it is built in. Any
FAIL makes the exit status 1. `--dev` adds the tools for developing drgnx (mutter, dbus-run-session, ImageMagick, a
pgtk Emacs) and the environment, container runtime and session launcher. Without any Emacs, the doctor prints the
installer command. Checks are defined with `drgnx-doctor-define`; modules will add their own (M4).

A check may be for one platform (`:platform 'linux` or `'macos`, as `drgnx-platform` says); on the other it is absent
from the results. The dev checks for mutter, dbus-run-session and a pgtk Emacs are Linux-only. macOS adds three
warnings with their facts: `macos-app` (`~/Applications/drgnx.app` exists; fix `drgnx macos-app`), `brew` (`brew` on
PATH, `/opt/homebrew/bin/brew` or `/usr/local/bin/brew`; the doctor may run without Homebrew on PATH) and
`drgnx-on-path` (fix: `~/.local/bin` in the shell's profile: `~/.zprofile` for zsh (or, with `SHELL` unset, when it exists), else `~/.profile`, as
`drgnx-doctor--shell-profile` says; the same rule as `install.sh`).

A check that returns nil is absent from the results; `drgnx-doctor-run` also takes a group name to run one group.
The **Terminal** group (`terminal`, `terminal-colours`, `terminal-mouse`, `terminal-keys`, `terminal-clipboard`,
`terminal-tmux`, `terminal-ssh`) reads the fact `:terminal`, which `drgnx-doctor-terminal-facts`
gathers: `drgnx-tty-facts` (the environment of the process the doctor runs in; inside tmux one `tmux show`, 1 s),
`:caps` and the fallback rows from the newest entry of `terminal-report.eld` for that kind of terminal, and `:os`.
Check This Terminal (`ui/terminal`) runs the same group with the selected terminal window's own capabilities and its
client's environment. A detail of several lines (the key table) is printed indented. See
[terminal.md](../guide/terminal.md#check-this-terminal).

`claude-adapter` (group Tools): the fact is `drgnx-agents-claude-adapter` (`drgnx-agents.el`), the adapter that the
claude profiles would run, with the name, version and npm prefix read from the `package.json` it links into. The
adapter is never run. The judgement is `drgnx-agents-adapter-problem`, the same one the onboarding Agents step and
the agent start use. The maintained package at `drgnx-agents-claude-min-version` (0.93.0) or newer is OK. The
deprecated `@zed-industries/claude-agent-acp`, an older version, or a program of no known package is WARN. The fix
is an npm command in the adapter's own global prefix, or `drgnx-agents-adapter-advice` when there is none (pnpm,
volta, a project's `node_modules`). None is INFO. A `package.json` is read only when it is a regular file of at most
64 KiB (`drgnx-agents--package-json-max`; a FIFO would block the read); otherwise it is no known package. A
pre-release version is compared without its `-…`/`+…` suffix. Tests: `test/unit/doctor-test.el` and
`test/unit/agents-adapter-test.el`.

The **Desktop** group's `window-manager` row reads the fact `:window-manager`, `(drgnx-platform-doctor-facts
&optional FRAME)` (see [Window managers](#window-managers-drgnx-platformel)); onboarding step 7 shows the same row
for the selected frame. Tests: `test/unit/doctor-wm-test.el`, `test/unit/onboard-wm-test.el`.

`timers` (group drgnx) reads the fact `:timers-report`: `timers-report.eld` and `hub-timers-report.eld` from the
state dir (`drgnx-doctor--timers-report`), which the last session and the last hub rewrite each time a timer stops
after failing 3 times in a row ([Timers](#timers)). OK "no timer stopped"; else WARN `KEY (FN): ERROR; …` with the
report's age, fix "report the error; drgnx starts the timer again at the next start". A report stays until the next
stop rewrites it, so an old one shows its age.

**Notices in the doctor.** The fact `:notices`, `(drgnx-doctor--notices)`, reads the session files of
`drgnx-notice-save` (never writes): `(:live (DATA…) :last DATA :crashed (DATA…))`. A file is *live* when its pid is a
running Emacs (`drgnx-notice-save-pid-live-p`); `last.eld` is the last session; a dead pid's file is *crashed*, and
ignored when its mtime is over 7 days old. `(drgnx-doctor-define-notices SOURCE &key group doc name)` defines the check
NAME (default SOURCE) from them: SOURCE's notices from the live files merged by key (the later `:at` wins), else from
`last.eld` and the crashed files; the status is the worst severity (else OK "no problems"); the detail is the texts
joined by "; " (the first 5, then "and N more") and " (this session)", " (this session, pid P, Q)" when more than one
is live, or " (from the last session, AGE)"; the fix is the first `:fix`; with no file at all, INFO "no session
recorded yet — start drgnx once". Tests: `test/unit/doctor-test.el` (`drgnx-doctor/notices-*`,
`define-notices-*`).

## Window managers (`drgnx-platform.el`)

Emacs cannot move a frame to another monitor by itself under Wayland, and a tiling window manager ignores
`set-frame-position`. An *adapter* knows one window manager (or none): its monitors, which one a frame is on, and
how to move a frame. Nothing here blocks, prompts or signals on an automatic path (frame creation,
monitors-changed, restore): every window-manager call is asynchronous with a deadline.

**Detection** is per frame, from the frame's own environment (`(getenv VAR frame)`, else the daemon's), because
one daemon serves frames from several sessions. `(drgnx-platform-detect ENV WINDOW-SYSTEM)` is pure (ENV is a
function VAR -> value) and tries the adapters in definition order:

| Window system | Order |
|---|---|
| `ns`, and batch Emacs on macOS (`drgnx doctor` in Terminal.app) | `ns` |
| `pgtk` | `sway` (`SWAYSOCK`), `hyprland` (`HYPRLAND_INSTANCE_SIGNATURE`), `niri` (`NIRI_SOCKET`), `kwin` (`XDG_CURRENT_DESKTOP` lists `KDE`), `gnome` (lists `GNOME`), else `other-wayland` (also pgtk with only `DISPLAY`) |
| `x` | with `WAYLAND_DISPLAY` (Emacs on XWayland): the compositor's adapter, as for pgtk. Otherwise `i3` (`I3SOCK`, or the root window's `I3_SOCKET_PATH`; only checked for existence), else `x11` |
| terminal frame | `tty` |
| none (batch) | `WAYLAND_DISPLAY` stands for pgtk, `DISPLAY` for x; neither: `none` |

`(drgnx-platform-wm &optional FRAME)` returns the name and caches it in the frame parameter `drgnx-platform-wm`;
it never starts a process. A terminal frame counts as a workbench frame elsewhere, so commands check
`display-graphic-p` themselves (the `tty` adapter explains).

**Calls.** `(drgnx-platform-call ARGV :env :timeout :callback)` runs a program without blocking. The callback gets
`ok`, `error` or `timeout` and the output, exactly once, never before the function returns; at the deadline the
process is killed and its later output dropped; a missing program is an `error` ("PROGRAM is not installed"); an
error in the callback is shown with `message`; standard error is read to the end before a failed call is reported;
output is decoded as UTF-8. Deadlines: `drgnx-platform-command-timeout` (2 s, commands),
`drgnx-platform-restore-timeout` (5 s, restoring frames), `drgnx-platform-doctor-timeout` (1 s, the doctor's and
typed commands' `drgnx-platform-call-sync`). `(drgnx-platform-process-env FRAME)` gives the session variables of
the frame as `"K=V"` strings for `:env`; an adapter function calls `(drgnx-platform-ctx-call CTX ARGV CALLBACK)`,
which adds them and the deadline of the operation.

**Monitors** are plists `(:name :make :model :serial :geometry (X Y W H))`. `(drgnx-platform-number-monitors)`
sorts them left to right, then top to bottom and adds `:number` and `:label` ("1 — eDP-1, 1920×1200", "2 — DP-2,
2560×1440, right of 1"). `(drgnx-platform-match-monitor SAVED MONITORS)` finds a saved monitor again: make, model
and serial (all non-empty), else the name, else the geometry. Under pgtk Emacs' monitor `name` is GDK's model
string ("Unknown" under sway), not the compositor's output name, and Emacs lists monitors in no stable order: an
adapter that talks to a compositor matches Emacs' monitors to the compositor's by geometry. For that reason the
monitors drgnx builds from a pgtk frame's `display-monitor-attributes-list` (the gnome adapter's) get the name
`""`: a name is identity only when an adapter that knows the compositor vouches for it (X11 and XWayland report
the real connector names).

**Public operations** (all take a callback; `(:error MESSAGE)` instead of a signal, whatever the adapter does:
a signal in its function, in its reply (a monitor list that cannot be numbered) or in a timer of its own; an adapter
that does not answer within its deadline plus `drgnx-platform-watchdog-margin` (1 s) gets `(:error "timed out")`,
once; a `:detect` function that signals matches nothing): `drgnx-platform-monitors`,
`drgnx-platform-frame-monitor`, `drgnx-platform-move-frame` (a command's path, 2 s), `drgnx-platform-place-frame`
(restoring, 5 s) and `drgnx-platform-can-move` -> `t` or `(REASON . FIX)`, e.g. GNOME: "GNOME does not let apps
move their windows", fix "press Super+Shift+→ or Super+Shift+←".

**Built in:** `x11` and `ns` (frame positions: the move keeps the frame's `fullscreen` value, clears it, sets
`left`/`top` to the target's workarea origin and re-applies it; a negative coordinate is written `(+ N)`, because a
plain negative integer counts from the right or bottom edge. macOS native fullscreen, a Space of its own, is for the
macOS tier to check), `gnome` (explains; the doctor asks Mutter's
`DisplayConfig` for the monitors, within 1 s), `other-wayland` (names the compositor, tells the user to use its
own key), `tty` and `none`. `sway`, `i3`, `hyprland`, `niri` and `kwin` are declared (detection, title, tool,
version command) and have monitor and move functions, described below; `hyprland` and `niri` are marked
`reported`, because their moves are tested on recorded or documented replies and not yet run on the real compositor
with two outputs; `kwin` is `verified` (run headless with two outputs in the window managers' container tier).

**sway and i3** share one implementation over `swaymsg` / `i3-msg` (section "sway and i3" of
`drgnx-platform.el`). Monitors come from `-t get_outputs` (active outputs only; the output `name` is what the move
command takes, and the monitor is matched to Emacs' by geometry). Moving is limited to Emacs' own window while
it has focus: `-t get_tree`, the focused window must be this process (sway: `pid`; i3, whose tree has no pid: the
`window` equal to the frame's `outer-window-id`) and the frame must have focus (`frame-focus-state`), else
`(:error "drgnx moves only its own window while it has focus: ...")`; then `[con_id=N] move container to output
NAME` (i3: `[id=XID]`) and `[…] focus` (the move does not carry focus), plus `fullscreen enable` for a fullscreen
window (`fullscreen enable global` for a global one). An output name with anything but letters, digits and `_.:-`
is double-quoted, so it stays one argument. If the move worked but the follow-up did not, the error says so ("the
window was moved but focus was not restored"); the callback has no success-with-warning. Restoring (`:place`) cannot rely on focus: the frame's `title` parameter is set to `drgnx [placing PID-N]`,
the tree is read at 0.1, 0.3, 0.7, 1.5 and 3 s (then every second) until a window with this pid and title shows
(i3: the window with the frame's X id; no title), the window is moved without taking focus, and the title is
put back whatever happens. All calls of one operation share its deadline (the second call gets what is left), so
the core's watchdog never fires first. Messages: "sway: swaymsg is not installed, so drgnx cannot move windows",
"sway did not answer within 2 s; the window was not moved", or sway's own `error` text.

**Hyprland and niri** (status `reported`: written from the sources and documented replies; niri runs in the window
managers' container tier, nested in a headless sway with its one output, where its output list, a restore's placement,
a command's move to that output and the refusal of an unknown output are checked — the move between two outputs is
not). Monitors come from `hyprctl -j monitors` (mode size divided by the scale, so the geometry is the
logical one Emacs sees) and `niri msg --json outputs`. The monitor a frame is on is Emacs' own answer for both
(`frame-monitor-attributes`, matched by geometry). A command move acts on the focused window only when its pid
is Emacs' and the frame has focus (`frame-focus-state`); otherwise `(:error "drgnx moves only its own window while
it has focus: ...")`. A restore sets the frame's `title` to `drgnx [placing PID-N]`, looks the window up by Emacs'
pid and that title at 0.1, 0.3, 0.7, 1.5 and 3 s, moves it without taking focus and puts the title back in every
case. All calls of one move share the operation's single deadline, so the watchdog margin is not raised. Hyprland
0.56 has two config types and `hyprctl dispatch` differs: a Lua config takes
`hl.dsp.window.move({ window = "address:0x…", monitor = "NAME", follow = … })`; a hyprlang config takes
`focuswindow address:0x…` and `movewindow mon:NAME [silent]` (and the focus is given back after a silent one). The
Lua form is tried first; the answer "Invalid dispatcher" marks a hyprlang instance, remembered per
`HYPRLAND_INSTANCE_SIGNATURE`. niri answers an unknown output with exit 0 and no effect, so the output is looked up
first and an unknown one is an error; the move is `niri msg action move-window-to-monitor --id ID OUTPUT`. (niri warps the
cursor to the target output on a restore too; that cannot be turned off). A hyprlang config splits a dispatcher's
arguments at spaces and commas, so a monitor name with whitespace, `,` or `;` is refused there; if the silent move fails after
the window was focused, the window that had the focus gets it back (best effort, a call of its own).

**KWin** (Plasma 6, status `verified`) has no tool, so the adapter loads a JavaScript file into KWin through its
scripting D-Bus API (`org.kde.KWin` `/Scripting` `loadScript`, then `start`, which runs the loaded scripts not running yet — not `run` on
`/Scripting/Script<id>`: KWin numbers a script by how many are loaded, so after an unload two calls at once can
share an id, and `run` would run the other call's script) and the script
answers with `callDBus` to a `Reply(s)` method Emacs registers for the length of the call. Only Emacs' own
`dbus.el` is used (no `qdbus`), and only `dbus-call-method-asynchronously` with the call's deadline as `:timeout`,
so restore may use it. The method lives under Emacs' unique bus name at an object path of its own per call:
`dbus-register-service` and `dbus-unregister-service` wait for the bus (RequestName, ReleaseName) and a well-known
name would make two calls share a reply. The script, the object and the temporary file (mode 0600) are removed on
success, error and deadline alike. `:monitors` lists `workspace.screens`; `:move` (the command) refuses a frame without focus,
as every adapter does, and moves KWin's active window only if it is Emacs' (by pid) and this very frame (its caption:
the frame's title, else its name), so never another frame of this Emacs; `:place` (restore) sets the frame's `title` to
`drgnx [placing PID-N]` (as sway, Hyprland and niri do), finds Emacs' window by pid and that title (else the only
normal window of that pid) from 0.1 s on, tries again while KWin does not know the title yet, and puts the title back
in every case — so a main window showing the same buffer (the same default title) is never the one moved. KWin places a new window when it first shows
it, which can come after a restore's move: so `:place` checks Emacs' own answer at 0.1, 0.3, 0.7, 1.5 and 3 s and
moves again while the frame is elsewhere, within the restore deadline ("KWin keeps the window on another screen; it
was not placed" when it never gets there). Without D-Bus support or a session bus, `:can-move` says so with a fix. The
monitor a frame is on is Emacs' own answer (`frame-monitor-attributes`, matched to a screen by geometry): Next and
Previous need it, and so does the monitor a restore saves. `:timeout` goes right after the handler in every
`dbus-call-method-asynchronously`: dbus.el sends a `:timeout` placed after the method's arguments as one more
argument, and the call fails ("Wrong type argument: D-Bus, :timeout"). A D-Bus error reply (KWin not running) ends
the call at once with that error; a silent KWin ends it at the deadline. Run against
`kwin_wayland --virtual` with two outputs (`test/live/drgnx-wm-other-test.el`); not run on a full Plasma session.

**Another compositor** (river, Wayfire, labwc, Cosmic, ...): call `drgnx-platform-define-adapter` from your
config. A new name goes before `x11` (so an adapter for an X window manager such as bspwm, awesome or xmonad
wins over plain X) and before the catch-alls `tty`, `other-wayland` and `none`; its `:detect` is tried after the
built-in compositors. Defining an existing name replaces only the keys you give.

```elisp
(drgnx-platform-define-adapter
 'labwc :title "labwc" :status 'reported
 :detect (lambda (env wsys) (and (memq wsys '(pgtk x)) (funcall env "LABWC_PID") t))
 :monitors (lambda (ctx callback)          ; CTX: (:frame :env :wm :timeout)
             (drgnx-platform-ctx-call ctx '("wlr-randr" "--json")
                                      (lambda (status out)
                                        (funcall callback (if (eq status 'ok) (my-parse out) (list :error out))))))
 :move (lambda (ctx monitor callback) ...))  ; CALLBACK: `ok' or (:error MESSAGE)
```

Keys: `:detect` (fn ENV WINDOW-SYSTEM), `:title`, `:tool` (program or nil), `:version` (argv or nil), `:status`
(`verified` = tested against the real thing, `reported` = from documentation), `:monitors` and `:frame-monitor`
(fn CTX CALLBACK), `:move` and `:place` (fn CTX MONITOR CALLBACK; `:place` defaults to `:move`), `:can-move`
(fn CTX -> `t` or `(REASON . FIX)`), `:doctor` (fn ENV -> plist `:monitors`, `:answers`; synchronous).

**The doctor.** `(drgnx-platform-doctor-facts &optional FRAME)` -> `(:wm :title :version :monitors :tool :tool-found
:answers :can-move :status :frame-positions :desktop)`, for `drgnx doctor` and commands only (synchronous). FRAME
defaults to the selected frame (batch: the process environment); a terminal frame or batch is placed by its
environment, and over SSH (`SSH_CONNECTION`, `SSH_TTY`) or without a display `:wm` is `none`. The version comes from
the adapter's `:version` argv, the program's own version flag with no IPC (`sway --version`, `i3 --version`,
`Hyprland --version`, `niri --version`, `kwin_wayland --version`); then at most one read-only query, the adapter's
`:doctor` (sway and i3 `get_outputs`, `hyprctl -j monitors`, `niri msg --json outputs`, Mutter's `DisplayConfig`,
`xrandr --listmonitors` in batch), skipped when the tool is missing or the version call timed out; each within
`drgnx-platform-doctor-timeout`. `x11` has no `:tool`: it moves frames by position, and xrandr only counts monitors.

Tests use `test/fixtures/wm/fake-wm.sh`, linked as `swaymsg`, `i3-msg`, `hyprctl` and `niri` into a temp bin: it logs
its arguments, prints the recorded reply a regexp picks (`DRGNX_FAKE_WM_MAP`) and can sleep or fail. A failing sway or
i3 row prints its marks: when each call to the fake tool started and ended (with its status), and when a call's time
limit or a placement's deadline fired, in seconds from the row's start, so a red names the stage that was late.

## Pane kinds (`wb/drgnx-panes.el`)

Every pane (Explorer, agents, terminal, help, …) is one data definition, a kind, made with
`(drgnx-pane-define-kind KIND :title :buffer :placeholder :home :size :view :slot :height :fill :on-show :on-focus :stack :companions :instance :instance-key :icon :start :actions :empty :content :own-header :fit :min-rows :collapsed)`
(the last eight are a tab's and a section's own keys, `drgnx-wb-define-tab` and `-define-section`'s). Every module, the Explorer, Buffers and Outline included, defines its panes this way; the row
`drgnx-grid/no-in-tree-caller-of-the-old-api` fails a call of `drgnx-wb-define-tab`, `-define-section` or `-define-area` in `core/`, `wb/`, `modules/`, the harness or the live tests (`wb/drgnx-area.el`, `wb/drgnx-wb.el` and `wb/drgnx-panes.el` are the data layer that keeps them).
`:home` is `left`, `bottom`, `right` or `editor`; `:title` may be left out (a `left` kind's section header then shows
only its ✕). Callers show and find panes by kind and never use the dock, area
or section API directly: `drgnx-pane-show` (`:buffer`, `:select`), `drgnx-pane-hide`, `drgnx-pane-toggle`,
`drgnx-pane-focus`, `drgnx-pane-window`, `drgnx-pane-kind`, `drgnx-pane-kinds`. `drgnx-pane-show` never changes
the selected window unless `:select` is given. `drgnx-pane-backend` (`grid`, the only backend) says where kinds live; the grid's :define forwards
a `left` kind to `drgnx-wb-define-section`, a `bottom` or `right` kind to `drgnx-wb-define-tab` (areas `panel` and
`right`), an `editor` kind (its `:buffer` a name) to a `drgnx-wb-place` rule, and `:fill` to
`drgnx-layouts-define-pane`. A tab defined with `:actions` (a function returning a string, or nil) has its own pieces at
the right of its area's tab row, before the ✕, while it is shown (the Debug Console's session chip and clear); the
row is a string built when it is drawn, so the tab's module calls `drgnx-wb-area-redraw` when they change. A tab
defined with `:icon` (a `drgnx-look-icon` name) shows it at 14 px before its title (the Debug Console's terminal);
the row's close is the kit's close button drawn as the Lucide x at 16 px, 8 px from the edge. A backend is an entry in `drgnx-pane--backends` (the functions for `:define`, `:show`,
`:hide`, `:window`, `:focus`, `:resize`, `:move`, `:stack`); the tiled grid registers `grid` there.

**Area companions.** A `right` kind (or a tab, `drgnx-wb-define-tab … :companions FN`) may show two more buffers with
its own: FN takes the tab's buffer and returns `(ABOVE BELOW)`, each a buffer or nil for none (the agent panel's header
and composer around its transcript). They are side windows of the area's side at slots -1 and +1, dedicated, of the
area's role (`right`), with the window parameter `drgnx-area-part` `above` or `below` (the main window has none, so
`drgnx-wb-area-window` and `drgnx-pane-window` stay the tab's, and the store counts only the main window as the
kind's pane), no mode line and width preserved. The area's tab row (`drgnx-area--tab-row`, so `none` in the lone right
area while its tab is the only one with content) goes on the topmost window (`drgnx-area--top-window`); the main window
under a companion has none. Each companion is fitted to its lines and its
header line, pixelwise (`fit-window-to-buffer`), at most 45% of the area's height in whole lines and never under the
window's least height rounded up to whole lines (an empty companion, such as a header before its rows, would ask for
one line, under its least height, and Emacs refuses such a resize whole). Emacs draws a header line only in a window
with room for it and a line, and the least height of a window too small for it counts none, so a companion that wants a
header line it does not draw grows a line at a time until it does; the companion that gets the tab row is fitted again
with it (`drgnx-area--put-row`: the companions are fitted before the row is placed). Its height is then preserved, so a frame
resize goes to the main window. A fit that does not take (the height unchanged while the lines want another) is
recorded in the window parameter `drgnx-area-unfitted` as `(:height H :want WANT)`; the next fit that takes clears it. It is fitted again when its size changes
(`window-size-change-functions` in its buffer) and when its owner calls `(drgnx-wb-area-fit-companions AREA
&optional FRAME)` after its lines changed. FN runs whenever the area shows the tab's buffer (show, tab switch,
`drgnx-wb-area-put-buffer`); a placeholder has no companions, and an area at the bottom has none. A tab switch to a
kind without them, `drgnx-wb-area-hide` and killing the main buffer delete them; killing a companion's buffer deletes
only its window, and `delete-window` on one (C-x 0) hides the area as on the main window. `drgnx-pane-resize` keeps
all three widths preserved. FN also gets a hub view's twin in another display class (`drgnx-view-patch-twin-of`,
a terminal frame beside a graphical one) when the env's routing put it in the area's window; FN returns that class's
companions (the agent panel: its header's twin of the class). A tab left on a twin remembers the view's own buffer too,
so once the twin is gone (no window shows its class) the tab comes back with the view's buffer and its companions,
not a placeholder. A tab left on a view that opens at its tail (`drgnx-view-sja-tail`, the agent panel's transcript)
with its window's point at the end remembers the point as `end` and comes back at the end the buffer has then, so it
follows the rows again. Test: `test/unit/wb-area-companions-test.el`, `test/ui/area-companions-gui-test.el`.

**Ownership.** `drgnx-pane-define-kind` records the module whose setup runs as the kind's owner
(`(drgnx-state-kind-owner KIND)`; nil for a kind defined at load, which is core's and stays until restart) and, in a
setup, pushes the undo "pane kind KIND". The undo runs only while KIND is still the definition this module made (two
modules defining one kind may be torn down in either order, `drgnx-module--claim`). It hides KIND on every frame
where it shows, `drgnx-pane-hide :by 'teardown` (the hide notes the size `:by auto`, so a size you chose is kept; a
`left` kind is not hidden, because that would close the whole dock, and its section just goes), then puts the previous
definition back or calls `(drgnx-pane-undefine-kind KIND)`, which removes KIND from `drgnx-pane--kinds` and from
its dock section, area tab or editor place rule (`drgnx-wb-undefine-section`, `-tab`, `drgnx-wb-unplace`). An
area's front tab is intent: the undo reads it first and notes it again `:by teardown` after the tab is gone, so it
names a kind nobody defines for a while (a panel shown meanwhile has that tab's blank placeholder). The module turned
on again defines the kind; a new kind that is in front in an area that shows is shown again `:by teardown`, and a
hidden area shows it at the size you chose at its next show. The leak census reads `drgnx-state--now`,
`drgnx-state--idle`, `drgnx-state--roles` and `drgnx-pane--kinds` (`drgnx-modules-fingerprint-registries`), so a
subscription, role or kind a module leaves behind is named in the per-test diff. Test: `test/unit/wb-state-own-test.el`.

**The write API.** `show`, `hide`, `focus` and `toggle` take `:by`, and three more operations complete them:
`(drgnx-pane-resize KIND PX :horizontal :by)`, `(drgnx-pane-move KIND TARGET ZONE :by)` and
`(drgnx-pane-stack KIND ONTO :by)`. Each runs inside `drgnx-state-with-write` (below): `:by` says who asked —
`user`, `auto`, `layout`, `restore`, `teardown` or `other`; nil is `user` inside a command and `auto` outside.
`resize` gives the dock its width (left kinds), the panel its height (bottom) or the right dock its width (right),
pixelwise as the areas do when they are made, keeps the windows' preserved size at the new one, and notes the size
as `:sizes` intent; it returns the kind's window, or nil when the kind does not show (the size is used at the next
show) or is an editor kind (no size of its own). The areas' own backend is gone from the product (`test/fixtures/areas-backend.el` registers it for the tests of the docks' data
layer, with no `:move` or `:stack`).
`hide` notes the size the pane had `:by auto`, whoever asked, and `show` of a bottom or right kind notes it as its
area's `:front`. Switching backends and replaying the
defined kinds into the new one is the grid's job (B3), not done here. Test: `test/unit/wb-panes-test.el`.

What the `areas` backend does with the edges:

- `:buffer` is a function, a buffer, or a buffer name (made when missing). A left kind ignores `show :buffer`
  (a section's buffer is its own).
- `hide` does nothing for a kind that is not shown: another view's left kind, or a bottom or right kind that is not
  the area's front tab. Hiding a left kind hides the whole left dock. An editor kind has no hide (so `toggle` of
  one that shows does nothing).
- `drgnx-pane-window` is nil for a non-front tab and for a left kind of another view. An editor kind's window is the
  one showing the last buffer `show` or `focus` put there on that frame (a function `:buffer` or a `show :buffer`
  included).
- `:size` and `:stack` are stored for the grid and not applied; the docks keep their own sizes.
- `:on-show` runs on every `show`, for every home.
- `show` without `:select` never moves focus. A view swap from a window inside the left dock leaves the dock
  first, so focus ends in the editor window rather than in the new dock.
- Redefining a kind with another home takes it out of its old dock; an editor kind's place rule goes when its
  `:buffer` or home changes.

## The grid (`wb/drgnx-grid-tree.el`, `wb/drgnx-grid.el`)

The tiled grid is Emacs's own window tree: a tile is a live window and a container is an internal window, so drgnx
keeps no second tree that could drift from it. Its snapshot, `TREE`, exists only as data: for full size, the layout
undo stack and saved layouts, and it is applied by rebuilding windows, never by setting a saved window parameter.

**The format.** A `TREE` is one of:

- `(row :px N :share F CHILD…)`: children side by side; `(col :px N :share F CHILD…)`: children stacked;
- `(tile :px N :share F :id I :kinds (ENTRY…) :shown ENTRY :dock DOCK :state PLIST)`: a tool tile, its stack, the
  entry shown, its dock (`left`, `right`, `bottom` or nil) and its kinds' own state. An entry is a kind, or
  `(KIND . KEY)`, one instance of a kind (an agent panel's session; KEY a string, number or symbol:
  `drgnx-grid-tree-entry-p`);
- `(editor :px N :share F :id I :tabs (FILE…) :shown FILE :point P :start S)`: an editor tile and its tabs by file.

`:px` is logical pixels (`drgnx-pixels-scale`) along the parent's direction, nil at the root; `:share` is the node's
part of its parent, in (0, 1]. `(drgnx-grid-tree-to-logical PX SCALE)` and `(drgnx-grid-tree-from-logical LOGICAL
SCALE)` convert, rounded half up as `drgnx-px` rounds, so logical → pixels → logical is exact at any scale.

**A scale change, a window resize.** The docks (the side bar, the panel, the right side) keep their logical px and
the editors take the difference, as VS Code's side bar keeps its width: `drgnx-grid-keep-dock-sizes` runs at each
window size change and at Nidhogg's scale change (`nidhogg-frame-scale-change-functions`), with the scale
`drgnx-pixels-scale` (display × UI scale). While the grid root keeps its size and scale, a dock's size is noted as its
logical size; when either changed (a monitor of another scale, the UI scale, the window resized, the echo area grown
with the font), each shown dock is given its logical size in the new pixels and a hidden one's `:sizes` intent is
moved to it. A dock never squeezes the editors below their least size (`drgnx-grid-min-px` per tile, summed along a
row): it gives way, and keeps the size it wants, so it is that size again once there is room. Other windows are not
touched. A windowed frame keeps its logical size across a scale change (Nidhogg); a maximized one is its monitor's
size, smaller in logical px at a larger scale. The resize step and `drgnx-grid-min-px` are logical (`drgnx-px` at the
frame's scale). `test/ui/grid-scales-gui-test.el` moves the session's monitor through mutter (`gdctl`) from 1.25 to 2
and back.

**Terminal frames.** `(drgnx-grid-home-size DOCK FRACTION MINIMUM &optional FRAME)` gives a dock FRACTION of the
frame's columns (lines for `bottom`), at least MINIMUM of them: its tile now, when it shows, and the size it comes back
at (the `:sizes` intent, by `auto`). ui/terminal-layout sizes its docks with it (`drgnx-tty-layout--homes`). The side
bar's leaf keeps its sections' heights (`:state` `:parts`, logical, top to bottom), so a side bar made again by
`drgnx-grid-apply-tree` (full size and back, a layout) has them as before. `test/tty/grid-test.el` runs six tiles in
tmux: resizes, a drag through SGR mouse reports, full size, the status row and a C locale.

**Validation.** `(drgnx-grid-valid-tree-p TREE)` is t or nil, and nothing is built from a tree it refuses. It refuses a
non-list, an object that cannot be written and read back (a buffer, marker, window or frame, also inside a tile's
`:state`), a depth over 16, more than 64 leaves, a non-symbol kind, a `:px` that is not an integer in 1–20000, a
`:share` outside (0, 1], a dock other than the three, and a row or col with fewer than two children. A kind no module
defines is valid: its tile becomes a placeholder until the kind returns. `(drgnx-grid-tree-leaves TREE)` lists the
leaves top-left to bottom-right.

**Zones and letters.** `(drgnx-grid-zone EDGES X Y)` says where a drop at X, Y lands on a tile with pixel EDGES (LEFT
TOP RIGHT BOTTOM): `left`, `right`, `above` or `below` in the outer quarter of that side (a split; exactly a quarter is
the middle), else `center` (a stack). A corner goes to the nearer side, a tie to the left or right. `(drgnx-grid-letters
N)` gives the switcher's letters: the home row first (`a s d f j k l ; g h`), then the other letters of a–z, at most 27.
Test: `test/unit/grid-tree-test.el`.

**A frame's tree.** `(drgnx-grid-tree &optional FRAME)` is FRAME's grid (`drgnx-grid-root`, the status bar's row left
out) as a `TREE`, its sizes logical pixels at FRAME's scale. A docked area is a `tile` whose `:state` is `(:area
AREA)`, the side bar one holding the kind `side-bar` with `(:view VIEW)`; an atom is one leaf (its main window's).
`(drgnx-grid-apply-tree TREE &optional FRAME)` arranges FRAME as TREE and answers non-nil:

- an invalid TREE changes nothing and gives one `drgnx-notify` warning;
- the live tiles whose ids TREE holds stay, the same window objects; the others are deleted and TREE's missing tiles are
  split off the kept ones (only splits, so the kept windows never move to another parent), each new window taking an
  equal part of the room it shares with those still to come (nine editors fit an 80-column frame). When the kept tiles
  are arranged otherwise than TREE has them, only the first stays and the rest is built around it;
- sizes are TREE's `:px` at FRAME's scale when a container's children add up to its size, else their `:share`s, set
  pixelwise by moving each child's trailing edge (`adjust-window-trailing-edge`), preserved sizes lifted for the call;
- a docked area or the side bar fills its new window through its own show, which `drgnx-grid-split-dock` hands the
  window (`drgnx-grid--into`); a tool tile shows its stack, an unknown kind its placeholder;
- no buffer is killed: an editor tile leaving the grid gives its tabs to the editor you used last.

**Full size.** `(drgnx-grid-full-size-toggle &optional WINDOW)`, the command `tile-full-size` (Full-Size Tile:
`C-k C-m`, `C-k RET` · `C-x w m` · Vim's `C-w o`, `C-w _`, `C-w |`), saves `(ID . TREE)` in the frame parameter
`drgnx-grid-full` (the `:arrangement` intent) and deletes every other tile of the grid (the status bar stays), past
`no-delete-other-windows`. Again, `drgnx-grid-leave-full-size` applies the saved tree: the same edges, ±0 px at the
same scale. While a tile is full size, every other grid command — a split, a tile shown, hidden, focused or resized, a
dock toggled — leaves full size first, then acts. The full tile's tab row carries an accent kit chip, the maximize icon and "Full size · 1 of N
· KEY back" (window parameter `drgnx-grid-full-note`, read by the chrome: at the right of an editor's row before the
split and more buttons, first in any other row and on a terminal; KEY from the profile), and the status bar says "full
size · N tiles" (`drgnx-grid-full-size-status`, the frame parameter `drgnx-grid-full-status`). Workbench remaps
`delete-other-windows`, `evil-window-delete-others`, `evil-window-set-height` and `evil-window-set-width` to it, so
`C-x 1` and those Vim keys never lose the layout. Zen is full size plus centred text: View: Zen (`drgnx-look-zen`) and
the Zen layout (`drgnx-layouts--zen`, its way back the layout's own: `drgnx-grid-forget-full-size`).
Tests: `test/unit/grid-tree-live-test.el`, `test/ui/grid-full-size-gui-test.el`.

**Placement on tiles** (work-space §9.3). With the grid on:

- **a file** goes to the editor tile you used last; it never covers the Work map (`drgnx-rules-never-cover-modes`,
  default `drgnx-work-map-mode`): another editor tile takes it, else a new one split from the map's right
  (`drgnx-rules--uncovered`);
- **a kind with instances** (`:instance` KEY → buffer, `:instance-key` buffer → KEY or nil; the agent panel's
  sessions, `drgnx-agent-panel--session-of`): the first shows as the kind always did (the right dock); a second key's
  buffer gets a tile of its own left of it, its stack holding `(KIND . KEY)`; from the third on they stack onto the last
  instance tile; a key that has a tile comes back to it (`drgnx-grid--show-instance`). Each instance's tab is titled
  by its buffer. A tile of the grid's own shows its kind's `:companions` as parts of its atom, fitted to their text
  (`drgnx-grid--companions`); `delete-window` on a part hides the tile;
- **the first show of a kind in `drgnx-grid-placements`** while the map shows (default: the Research Trail): a tile
  below the map, or, when the frame is narrower than `drgnx-grid-narrow-px` (1200 logical px) and the `:narrow` kind
  (Detail) shows, stacked onto its tile or split below its dock (`drgnx-grid--place`);
- **a package's own `display-buffer-in-side-window`** for a buffer no rule places: a **temporary tile** on that side
  of the grid (`drgnx-grid-temporary-tile`: `drgnx-tile-temporary` t, sized by the call's `window-width` or
  `window-height`, else a quarter), never a side window; `delete-window` deletes it;
- **the popup lane** borrows the panel when it shows and is not selected, else it is a temporary row under the grid
  (`drgnx-grid-popup-row`, role `popup`, no tile); ending it leaves the grid as it was, to the pixel
  (`drgnx-grid-end-popup-row`).

While a temporary window shows, `drgnx-grid-tree` answers the tree from before the first of them (frame parameter
`drgnx-grid--good`, the last good tree): temporary windows are never saved. **A grid a package collapsed** — two or
more tiles gone in one change, past the grid's own hides (a package's `delete-other-windows` with
`ignore-window-parameters`, or `set-window-configuration`) — is pushed as it was on the layout undo stack
(`drgnx-grid-push 'foreign FRAME TREE`; `drgnx-grid--watch-foreign` on the store's `windows-changed`, which already
coalesces a burst of window changes into one event, so the watch needs no timer of its own). Close Pane (`Esc`, `q`) on a tool tile hides it.
Tests: `test/unit/grid-rules-test.el` (`drgnx-grid-rules/`).

**Moving tiles** (`wb/drgnx-grid-ops.el`, loaded with the grid). A tile is its whole atom (`drgnx-grid--tile-root`),
named by its main window (`drgnx-grid-tile-main`).

- `(drgnx-grid-neighbour WINDOW DIRECTION)`: the tile whose facing edge meets WINDOW's tile's in DIRECTION (`left`,
  `right`, `up`, `down`) and overlaps it most, the one at the cursor's line or column first; by pixel edges across atoms
  and docks; nil at the grid's edge. Focus Tile (`drgnx-grid-focus-direction`, under `drgnx-wb-focus-direction`).
- `(drgnx-grid-move WINDOW TARGET ZONE)`, ZONE `left` `right` `above` `below` or `center` (a stack): WINDOW's tile's
  state (`window-state-get` of its atom with every window parameter made persistent for the call, so ids, stacks,
  tabs and roles travel) is put into half of TARGET's tile, split on ZONE; the space it leaves goes to its neighbour
  (R3). Every other tile keeps its edges.
- `(drgnx-grid-swap A B)`: the two tiles' states trade places; the places keep their sizes.
- `(drgnx-grid-stack WINDOW ONTO)`: an editor's tabs onto an editor, a tool tile's kinds (a docked area's shown tab)
  onto a tile of the grid's own; `(drgnx-grid-unstack WINDOW)`: the shown tab into a new tile beside, right when the
  tile is at least as wide as tall, else below.
- `(drgnx-grid-resize-mode)`: a transient map; each arrow moves the tile's edge on that side one step
  (`drgnx-grid-resize-step-px`, 24 logical px; a column or a line in a terminal), the opposite edge at the grid's edge.
  While it is on, the tile's tab row carries `drgnx-grid-resize-note` (an accent kit chip, the `move` icon and "Resize
  · Esc"; window parameter `drgnx-grid-mode-note`, placed as the full-size chip is), removed by the map's exit.
- No room (`drgnx-grid-room-p`: the tile split in two below the least tile size, `drgnx-grid-min-size`): a move, an
  unstack or a split (`drgnx-grid-split-tile`, the groups' split) changes nothing and says "No room there"; the
  automatic placements fall back to their dock instead. A move first pushes the grid (`drgnx-grid-push` `move`); a
  docked tile moved or swapped loses `drgnx-tile-dock`. The pane backend's `:move` and `:stack` are these.
- **Drag and drop** (`drgnx-grid--drag`, while `drgnx-grid-drag`): `down-mouse-1` on the grip (`drgnx-grid--grip`: the kit's `grip-vertical` glyph through `drgnx-face-glyph`, ASCII `::` on a non-UTF-8 terminal;
  map `drgnx-grid-grip-map` on the tab line and the header line) starts it: on a tool tile's row (`drgnx-grid--tab-row`),
  a docked area's (`drgnx-area--tab-row`, its header line) and an editor's (`drgnx-chrome--grip`, the row's leading
  room). A press on a tab (`drgnx-grid-tab-press`: a tool tile's, from `drgnx-grid--tab-press`, or an editor's, from
  `drgnx-chrome--tab-press` with its buffer) is a click when released on the row (the release is read with `read-key`:
  on a terminal it is xterm-mouse's bytes, decoded only through `input-decode-map`), else a drag of that kind or buffer
  (`drgnx-grid--drag-source` unstacks it into a tile of its own first when it is one of several tabs). The loop reads events under `track-mouse`, with `read-key` too (a
  terminal's motion and release are xterm-mouse's bytes); each movement
  finds the tile and zone (`drgnx-grid-drop-target`, `drgnx-grid-zone`) and replaces only that tile's row line
  (`drgnx-grid--row-param`: the tab line, or a docked area's header line) with "⤓ drop: …" (face `drgnx-grid-drop`);
  the release calls `drgnx-grid--drop` → `drgnx-grid-move`; Esc or `C-g` cancels; the row comes back in an
  `unwind-protect`. Itself, no tile or no room: "Nothing moved". Stacking onto a docked area is not a stack
  (`drgnx-grid-stack`'s rule), so it says "Nothing moved" too.
Tests: `test/unit/grid-moves-test.el`, `test/unit/grid-drag-test.el`, `test/ui/grid-drag-gui-test.el` (pointer events
from `drgnx-uitest-drag-events` on a frame of its own); I11 in `test/live/drgnx-invariants-test.el`.

**The layout snapshot and the undo stack** (`wb/drgnx-grid-frames.el`, loaded with the grid). `(drgnx-grid-snapshot
&optional WHY)` is every workbench frame's place in the layout as data that reads back: `(:at TIME :why WHY :frames
(FRAME-SNAP…))`, each FRAME-SNAP `(:id N :role main|aux :monitor KEY :geometry (L T W H) :shell PLIST :tree TREE :full
ID)` — the main frame first; KEY is `drgnx-monitors--identity`'s; TREE is `drgnx-grid-tree`'s, the tree it goes back to
while a tile shows full size, whose id is :full; :id is the frame's own number (`drgnx-grid-frame-id`, in a weak
table, not a frame parameter; a frame a restore makes again gets its old number). Terminal frames take no part (batch frames do, being all the initial terminal's).
`(drgnx-grid-restore SNAP)` makes again an aux frame SNAP has that is gone (`drgnx-frames--new`), applies each TREE
(`drgnx-grid-apply-tree`), puts each graphical frame at its geometry, shows its full-size tile again, and deletes the
aux frames SNAP lacks, their editors' buffers going first in the main frame's last-used editor's tabs (nothing killed,
saved or asked); a SNAP that `drgnx-grid-valid-snapshot-p` refuses changes nothing and gives one notice.
`(drgnx-grid-push WHY &optional FRAME TREE)` pushes a snapshot onto `drgnx-grid--stack` (newest first, at most
`drgnx-grid-stack-max`, 20; WHY one of `drgnx-grid-push-whys`); with FRAME and TREE, that frame's part is TREE (the
tree before a collapse); a snapshot equal to the newest (time and why aside) is not pushed again. The moves push
`move` before they change anything; Restore Previous Layout (`layout-restore-previous`, `drgnx-grid-restore-previous`)
pops and restores, or says "No earlier layout".
A frame already as SNAP has it (tree, full size, geometry) is left alone, and only the frames a restore changed get
their chrome again.
Tests: `test/unit/grid-snapshot-test.el` (`drgnx-grid-snapshot/`: the stack, one frame; batch cannot make a second
frame) and `test/ui/grid-snapshot-gui-test.el` (`drgnx-ui-grid-snapshot/`: aux frames made, closed and restored).

**Monitor fold-in and return** (`wb/drgnx-monitors.el`). `drgnx-monitors--monitors-changed`
(`display-monitors-changed-functions`) notes, at the first change of a burst, each aux frame's monitor key and
FRAME-SNAP (`drgnx-monitors--fold-seen`: the window manager may move a frame off a monitor that went away before the
burst ends), and debounces `drgnx-monitors--fold-settle` to 1 s of idleness (key `monitors-fold`; idle, as the
refresh is, so it never runs inside a command or a follow). Settled, each noted key that
`drgnx-monitors--present-p` (`display-monitor-attributes-list`, by name, else geometry) no longer finds is folded
(the frames on it matched with `drgnx-monitors--same-p`),
and each folded key that is present again comes back.
- `(drgnx-monitors--fold KEY &optional SEEN)` pushes `fold-in`, then for each aux frame on KEY: its editors' buffers go
  first in the main frame's last-used editor's tabs (`drgnx-grid--fold-buffers`), the tool kinds of its tiles that the
  main frame lacks are shown there (`drgnx-grid-show`: their dock's tile, or a new one), the entry `(:snap FRAME-SNAP
  :tabs NAMES :kinds KINDS)` (what the main frame did not have) goes under KEY in `drgnx-monitors--folded`, and the
  frame is deleted. Nothing is killed, saved or asked.
- `(drgnx-monitors--unfold KEY)`: the main frame gives back each entry's tabs and kinds (a kind in front is hidden,
  one behind is taken off its stack), then `drgnx-grid-restore` makes the frames again from a snapshot of now plus
  the entries' FRAME-SNAPs: their buffers as they are now, each at its geometry.
- `drgnx-grid-restore` folds an aux FRAME-SNAP whose `:monitor` is absent instead of making it
  (`drgnx-monitors--fold-snap`); a restart's restore of a window whose monitor is gone folds it
  (`drgnx-monitors--placing`). `drgnx-monitors--folded` is saved with the main frame (`:monitors-folded`, checked by
  `drgnx-monitors--folded-p` when read back) and checked again a second after the restore.

Tests: `test/unit/wb-monitors-fold-test.el` (`drgnx-monitors/`: the debounce, a restore folding, the saved list) and
`test/ui/monitors-fold-gui-test.el` (`drgnx-ui-monitors-fold/`: fold and return of live frames, monitors faked;
`fold-and-return` unplugs a real monitor under sway, `:compositor`).

**Move to New Window** (`wb/drgnx-grid-frames.el`). `(drgnx-grid-move-to-new-frame &optional WINDOW)` pushes
`tear-out` and lets the tile leave its frame as a move does (`drgnx-grid--delete-tile`; a frame's last editor stays,
empty). In a new aux frame (`drgnx-frames--new`) it is the only tile, with a fresh id and no dock: an editor as its
window's state (`drgnx-grid--state`: buffer, tabs, start, point, parameters), a tool tile made again from its stack
and buffer (`drgnx-grid--tool-tile`, `drgnx-grid--put-buffer`), so its companions (a conversation's header and
composer) are made with it and fitted to the new window, then given its start and point. A whole atom's state cannot
be put into a frame's only window: `window-state-put` fails with "Cannot resize window". `(drgnx-grid-move-tab-to-new-frame &optional WINDOW KIND)`, the command
`move-editor-to-new-window` ("Move to New Window"), takes one tab: an editor's file among others leaves the tabs
(`drgnx-chrome--close`), a kind among a stack's others leaves the stack (`drgnx-grid--fill-leaf` makes its tile there),
a docked area's other tab is shown first; a tile's only tab moves the tile. A tab's or the grip's right click
(`drgnx-grid-tab-menu-click`, bound in `drgnx-grid--tab-map`, `drgnx-grid-grip-map`, `drgnx-chrome--tab-map` and
`drgnx-area--tab-map`) pops `drgnx-grid-tab-menu`. A drag released outside every frame never reaches Lisp (probe P4,
the tiling ledger), so the menu and the command are the ways; a drop outside does nothing.

**Each window's shell** (`wb/drgnx-frame-shell.el`). Frame parameter `drgnx-shell`, `(:title BOOL :rail BOOL :right BOOL
:place PLACE)`, given on first ask by `(drgnx-shell-defaults TREE)`: `:rail` nil when the tree is only Work (an editor in
`drgnx-shell-focus-modes`) and its Detail, or one conversation (`drgnx-shell-focused-p`). `(drgnx-shell-get FRAME
KEY)`, `(drgnx-shell-set FRAME KEY VALUE)`: `:rail` writes the kit's `drgnx-rail` frame parameter (`hidden` or nil),
`:right` shows or hides the right dock's tile (`drgnx-grid-toggle-dock`), `:title` is the title bar's to read. The
commands `shell-toggle-rail`, `-title`, `-right` act on the selected frame. `(drgnx-shell-right-for PLACE)` is
`work-detail` for `work`, `agents-side` (a placeholder kind until it is defined) for every other place.
Tests: `test/unit/wb-shell-test.el` (`drgnx-shell/`), `test/ui/tiling-frames-gui-test.el` (`drgnx-ui-tiling-frames/`).

**The tile switcher** (`wb/drgnx-switcher.el`, module `ui/tiles` in `modules/ui/drgnx-tiles.el`: the command
`tile-switcher`, its timers' owner, a teardown that closes it and deletes the pool). The model is pure over items,
plists `(:window W :frame F :rank N :edges (L T R B) :local EDGES :terminal BOOL :title S :monitor NAME :letter C)`:
`drgnx-switcher-items` collects every tile (by its main window) of `drgnx-switcher-frames` (the selected frame first,
then by monitor and position; child frames and the daemon's initial frame left out), `:edges` in layout pixels;
`drgnx-switcher-assign` letters them by rank and reading order (`drgnx-grid-letters`); `drgnx-switcher-neighbour
ITEMS FROM DIRECTION` is the nearest centre in that half-plane, across frames; `drgnx-switcher-cards` picks the 12
largest of graphical frames. Cards are pooled child frames (`drgnx-switcher--pool`, made on first use, hidden on close,
deleted by the teardown), centred on the whole tile (`drgnx-switcher--tile-edges`: an atom's root, so the side bar's
and the agent panel's cards centre on all their windows), each one popup card (tiling.html's `.letter`): the popup
surface (`drgnx-surface-overlay`, remapped on the card's buffer and its frame's background), the letter in
`drgnx-ui-heading` at 42 logical px over the caption in `drgnx-text-muted` and `drgnx-ui-caption`, each line centred by pixel spaces with 18 px at the sides, and a 2 px `child-frame-border` ring, its
colour per card frame: `drgnx-focus-line`'s on the current item, else the popups' own ring (high contrast) or the
surface's. A card's frame is `drgnx-minimap-exclude`: no scroll bar strip, which would widen its right fringe by 12 px, cut each line's last characters and draw a truncation glyph there (the look scenes' `drgnx-look-scene-cards-fit` fails a card whose text is wider than its window). The caption (`drgnx-switcher--tile-title`) is an editor's shown tab and "editor" ("(current)" on yours, "a
stack of N" for several tabs), a tool tile's kind (with "· a stack of N"), the side bar's view; the echo area holds
`drgnx-switcher-hint` (the letters and keys as kit key hints, cleared on close when still shown), as Resize Tiles holds
`drgnx-grid-resize-hint`; a tile placeholder's line is a kit row in the selected state (`drgnx-ui-kit-row-face`,
remapped by focus) with its keys as key hints; the rest get an overlay letter (`before-string`, inverse video, the
overlay's `window` the tile's). Keys go through a transient map whose default binding is `drgnx-switcher-key`, left by every close (its exit
function is kept in the state) (`drgnx-switcher-handle EVENT` returns `closed`, `quit`, `picked`, `swapped`, `moved` or `replayed`); a replayed key is put on
`unread-command-events`. The gate: `:ready` is set by the layer timer `(switcher . ready)` after
`drgnx-switcher-pop-in` (0.12 s; `drgnx-switcher-one-frame` under reduced motion), owner `ui/tiles`; a letter before it
is replayed. Shift and a letter swap with `drgnx-grid-swap`, inside one frame only.
Tests: `test/unit/switcher-test.el` (`drgnx-switcher/`), `test/ui/switcher-gui-test.el`, `test/tty/switcher-tty-test.el`.

**The Esc double tap** (`wb/drgnx-esc.el`, `drgnx-esc-mode`, turned on by `ui/tiles`) has three parts and never reads
an event itself:
- `drgnx-esc--note` on `post-command-hook` records the command and `drgnx-timer-now` of every Esc (`last-command-event`
  `escape` or ESC), whoever ran it. Close Pane's and quick help's maps sit in front of the detector, so their runs are
  seen only there; a second Esc such a map ran as a cancel opens the switcher from the hook. Close Pane counts only
  when it closed nothing (`drgnx-close--closed`).
- `drgnx-esc--map` at the front of `emulation-mode-map-alists` (placed by `drgnx-modal-order-alists` right after the
  modules' `drgnx-modal-front-alists`: after Close Pane's and quick help's, before the modal engine's) binds `<escape>` to `drgnx-esc`: within `drgnx-esc-double-tap` of a
  cancel (`drgnx-esc-cancel-commands`) it opens the switcher (never for an Esc a keyboard macro replays: its keys are
  not taps, so Vim's `q a A ! Esc j q @ a` leaves insert state), else it runs what `<escape>` means without the map
  (`key-binding` with `drgnx-esc--on` nil), or gives an unbound Esc back as ESC. In a buffer of
  `drgnx-esc-process-modes` it runs the major mode's own binding every time (so a terminal tile gets its Esc ahead of
  evil's).
- A filter on `input-decode-map`'s `<escape>` (graphical terminals) or ESC (text terminals, wrapping the sequences map
  that was there) decides at once in a process buffer, the minibuffer, under evil (its own `evil-esc` delay makes a
  lone `<escape>`), outside the reading of a key sequence that ends in that Esc (a `define-key` or `lookup-key` through
  ESC gets the map as it was) and where `<escape>` is bound; in a text terminal bytes already waiting go on through the sequences map with ESC → `drgnx-esc-double`
  added (escape sequences decode; Alt+Esc is the double). Else it waits the window with `sit-for`: a second Esc
  decodes as the event `drgnx-esc-double` (bound in the front map), another key leaves ESC and that key, none leaves
  the ESC.
The switcher opened by a double tap gets `drgnx-switcher-quit-until`: an Esc before it closes the switcher and runs
`keyboard-escape-quit` (`drgnx-switcher-handle` returns `quit`). `C-<escape>` is Switch Tile in every profile and a
reserved terminal key (`drgnx-term-reserved-keys`); Esc itself always goes to a terminal's program
(`drgnx-term-program-events`), whatever the profile binds it to. The fallback layer's F6 prefix reads an Esc alone as
`escape`, so F6 Esc is `C-<escape>` on a legacy terminal. Tests: `test/unit/esc-test.el` (`drgnx-esc/`),
`test/tty/esc-tty-test.el`, `test/ui/esc-gui-test.el`.

### Tiles and the `grid` backend (`wb/drgnx-grid.el`)

`drgnx-grid-mode` (global) makes `grid` the pane backend (`drgnx-pane-backend`): pane kinds then live in **tool
tiles**, ordinary windows of the frame's window tree, not side windows. Callers keep calling `drgnx-pane-show`,
`-hide`, `-focus`, `-window` and `-resize`; the backend is registered in `drgnx-pane--backends` from
`wb/drgnx-grid.el`.

- A **tool tile** has the role `tile` (chrome `tile`: the tab row of its stack on its tab line, no mode line),
  `drgnx-pane-stack` (its kinds, the shown one first), `drgnx-tile-id` (an integer, per frame), `drgnx-tile-dock`
  (`left`, `right`, `bottom`, nil once moved off its home), `no-delete-other-windows`, `no-other-window`, and a
  `delete-window` parameter that hides it. It is dedicated (`drgnx`), so `display-buffer` never puts another buffer
  there.
- An **editor tile** is an editor window (role `editor`) with a `drgnx-tile-id` and `no-delete-other-windows`; its
  `delete-window` refuses the last one. So `delete-other-windows` called from Lisp keeps the other editor tiles too;
  code that wants one window deletes the others by their own `delete-window`, which hides a tool tile (the
  Work fixture's `drgnx-work-thirty-only-window`). Turning `drgnx-grid-mode` off gives the editor windows these parameters back, and
  once a frame has no tile its grid frame parameters are emptied (`drgnx-grid--release`).
- `(drgnx-grid-root &optional FRAME)` is `window-main-window`; `(drgnx-grid-tiles &optional FRAME FILTER)` lists the
  tiles in reading order (`editor`, `tool` or nil for both); `(drgnx-grid-dock DOCK &optional FRAME)` is the tile
  docked there; `(drgnx-grid-toggle-dock DOCK)` hides it or shows it with the kind it showed last.
- **Where a tile goes.** The left and right docks run the frame's full height beside the whole grid; the bottom dock
  sits under the part between them. A hidden dock comes back beside the tiles it gave its space to (frame parameter
  `drgnx-grid-memory`, keyed by dock, or by kind for a tile without one: `(:side :neighbour IDS :px LOGICAL :dock)`),
  else at its dock. A kind whose dock tile shows joins its stack. The size is the dock's `:sizes` intent, else the
  kinds' `:size` in columns or lines, clamped so both the new tile and its neighbour keep `drgnx-grid-min-px` (120
  logical px; in a terminal `drgnx-grid-min-columns` 12 and `drgnx-grid-min-lines` 3). With no room it says "No room
  there" and changes nothing.
- **Hiding** deletes the window with its space going to its sibling only, and inside the sibling only to the tiles
  along the deleted edge: the others' sizes are preserved for the delete (Emacs's `delete-window` gives the space to
  `window-left` or `window-right`).
- Each kind's buffer, start and point per frame are kept in a weak table (`drgnx-grid--kinds`), not a frame
  parameter, so the saved frame state never holds a buffer. A killed buffer brings its kind's placeholder.
- While the mode is on, `balance-windows` balances only editor tiles (`drgnx-grid--balance-editors-only`: the tool
  tiles' buffers are `window-size-fixed` for the call), and a new editor window becomes an editor tile (the store's
  `windows-changed`).

The rules, each a test in `test/unit/grid-rules-test.el`:

| | Rule |
|---|---|
| R1 | Showing a kind already in a stack brings its tab to the front; the window and every edge stay |
| R2 | Showing a hidden tile takes space only from its neighbour |
| R3 | Hiding a tile gives its space back to that neighbour only |
| R4 | A tile keeps its pixel size across hide and show (±0 px) |
| R5 | Tool tiles never take focus unless asked |
| R6 | A tool tile shows only its kinds' buffers; killing one shows the placeholder |
| R7 | Nothing splits, resizes or makes a frame on its own: `delete-window` on a tool tile hides it, `balance-windows` and `delete-other-windows` leave the tool tiles |
| R8 | The last editor tile stays |


### Docked tiles and atoms: the side bar, the panel, the right side

`core/workbench` turns `drgnx-grid-mode` on, so the left dock, the panel and the right dock are **docked tiles**, not
side windows. Their contents stay where they were: the dock's sections (`wb/drgnx-wb.el`) and the areas' tabs
(`wb/drgnx-area.el`: buffers, starts and points, placeholders, companions, contextual tabs, the tab row) keep their
data and their API. Only their windows are made and deleted by the grid while it is on (`drgnx-wb-grid-p`):

- `(drgnx-grid-split-dock DOCK &optional PX FRAME KINDS)` splits the dock's window as R2 says, at PX pixels (the
  dock's `:sizes` intent, the area's `:size`, `drgnx-wb-dock-columns`), and gives it `drgnx-tile-dock` and an id. An
  area's window keeps its role (`panel`, `right`, chrome `area`); a section's keeps `dock`.
- `(drgnx-grid-remove-dock WINDOW)` deletes the tile whole (its atom) as R3 says and remembers where it was in
  `drgnx-grid-memory` under its dock.
- **Atoms.** `(drgnx-grid-add-part WINDOW SIDE &optional PX)` splits a part off a tile and makes the tile's windows one
  atom (`window-make-atom`): a split from any of them goes beside the whole tile, and `delete-window` on one hides the
  tile. Parts carry `drgnx-tile-part`. An area's companions (the agent conversation's header and composer around its
  transcript) are parts of the area's tile; the dock's sections are parts of the side bar's tile, the first section
  its main window, each further one split below at its `:height` share of the dock. `(drgnx-grid-delete-part PART)`
  deletes one part alone (a tab switch to a kind without companions); a tile left with one window is no atom.
- `drgnx-grid-tool-tile-p` counts a docked tile's main window, never its parts; `(drgnx-grid-dock 'left)` is the side
  bar's first section.
- The pane kind `side-bar` (`:home 'left :sidebar t`) is the whole left dock: showing it shows the current view's
  sections, its window is the first section's, hiding it hides the dock. A `:sidebar` kind defines no section.
- The grid's root (`drgnx-grid-root`) is `window-main-window` less the status bar's row: with the bar across the
  frame, the frame's root holds the grid and the bar, and a split of the grid's root gets a parent of its own, so
  the bar stays the root's last child (the bar's own repair would otherwise delete and split it from a timer). The
  bar keeps the bottom dock's height when it does rebuild its row.
- The left and right docks split the smallest window holding every tile not docked on their side, so every editor
  group gives its share of the width, as to a side window; the bottom dock splits the part between the side docks.
  Every split is pixelwise (`window-resize-pixelwise`), else a size comes back rounded to whole lines.
- With the grid off (`drgnx-grid-mode` -1) the backend stays `grid`: there is no other. The batch tests of `wb-area`, `wb-dock`, `wb-rules` and `wb-state` cover the docks' data layer, which
  still makes side windows when no grid is on (`drgnx-area--create`, `drgnx-wb-show-sidebar`).

`window-swap-states` cannot swap atoms (on two parts it swaps those two windows only, on two atom roots it signals),
so moving an atom goes through its state (`window-state-get` on the root). Test: `test/unit/grid-atoms-test.el`.

### Placeholders and the saved grid (`wb/drgnx-grid.el`, `wb/drgnx-persist.el`)

- A tool tile whose kind has no `:placeholder` function and no buffer to show, or whose kind is not defined, shows the
  **tile placeholder** ` *drgnx tile: KIND*` (`drgnx-grid-tile-placeholder`, mode `drgnx-grid-placeholder-mode`): one
  line naming the kind (its title, or the bare symbol when undefined) with `RET` (`tile-placeholder-open`: the kind's
  content when defined, else `drgnx-grid-pick-kind`) and `x` (`tile-placeholder-close`: `drgnx-grid-hide`).
- The pane backends have three optional operations (`drgnx-pane--call-optional`): `:keeps` (a module's teardown leaves
  a kind where the backend keeps it: the grid's `drgnx-grid--tile-of`, so a tile is never hidden by a module going
  off), `:undefined` (`drgnx-grid--kind-undefined`: the kind's tiles show its placeholder in place, the tree and sizes
  unchanged) and `:defined` (`drgnx-grid--kind-defined`: tiles showing the kind's placeholder show its content).
- **Format 3** of `workbench.eld` (`drgnx-persist-version`): each window is
  `(:role :monitor :shell :tree TREE :memory MEMORY :roots :extra)`, plus `:geometry` and `:fullscreen` for a
  graphical one. TREE is `drgnx-grid--frame-snapshot-tree` (the tree behind a full-size tile), its editor nodes' tabs
  as files (with the tabs still waiting to be visited) and `:shown` the last file shown when a page is in front.
  MEMORY is `(:docks DRGNX-GRID-MEMORY :sizes ((KEY . PX)…) :view VIEW)`: the `:sizes` intents of `left`, `panel` (the
  home `bottom`) and `right`, and the sidebar view.
- The restore (`drgnx-persist--restore-frame`) checks TREE with `drgnx-grid-valid-tree-p` (one notice and no change
  when it fails), visits each editor node's shown file, clears the live tiles' ids (so every tile is made from TREE)
  and applies it (`drgnx-grid-apply-tree`); then each editor tile gets its tabs (the others visited at idle), and
  MEMORY comes back: the sizes and view as intent `restore` (a missing size clears it, each clamped to the frame), the
  grid memory only when it is plain data. Until the first command, a change of the frame's size applies TREE again
  while the frame's tiles are still TREE's (`drgnx-persist--refit`).
- A format-2 file is migrated on read (`drgnx-persist--from-v2`): `drgnx-persist--grid-from-v2` builds the side bar
  (`:left`), the editor groups (`:groups`, side by side, or stacked when the saved window state's first split was
  vertical) over the panel (`:panel`), and the right side (`:right`), at their saved pixels clamped as before; their
  `:px` become MEMORY's `:sizes`. Other versions are ignored. Tests: `test/unit/grid-persist-test.el`,
  `wb-persist-test.el`, `wb-persist-edge-test.el`.

### Layouts on the grid (`modules/tools/drgnx-layouts.el`)

A layout is a way to build a grid TREE; applying one is `drgnx-grid-push 'preset` (so Restore Previous undoes it)
then putting a tree back, never deleting windows by hand. User guide: `docs/guide/layouts.md`.

- `drgnx-layouts` holds the built-ins as plists: `:left` (a side-bar view, or nil), `:right` and `:panel` (an area
  tab or pane kind, `keep` for the current dock, nil for none), `:editor` (a shape) and `:px` (sizes, a number or
  `(logical N)`, `drgnx-layouts--px`). `:frames (A B)` (Work + Code) builds A in this window and B in a second one
  on the second monitor (`drgnx-layouts--apply-frames`, reusing the window marked `drgnx-layouts-second`); a user's
  `:tree` is copied as it is, an old `:windows` entry is read through `drgnx-persist--grid-from-v2`.
- A shape (`drgnx-layouts-define-shape NAME FN`) is a function of (EDITOR WIDTH HEIGHT SCALE) returning the editor
  part of the tree from the current editor area: `drgnx-layouts--beside EDITOR KINDS` puts pane-kind tiles to its
  right. `drgnx-layouts--build-tree` joins the side bar, the editor part, the panel and the right side with
  `drgnx-grid-tree-join`; a dock's tile keeps its current id when the layout keeps it, so its buffer is not remade.
- A pane (agent, browser, …) is a pane kind with a `:fill` (`drgnx-layouts-define-pane KIND FILL TITLE` →
  `drgnx-pane-define-kind`): a kind a module defines goes with the module, and its tile shows the kind's placeholder
  until it is defined again, when it fills in place.
- Each frame remembers each layout's last arrangement (`(:tree :full)`, frame parameter `drgnx-layouts-state`);
  coming back puts it back (`drgnx-layouts--put`, visiting each editor's files). Reset Tiles (`tile-reset`) builds the
  current layout fresh.
- The arrangements live per project in `$XDG_STATE_HOME/drgnx/layouts/PROJECT.eld` (`drgnx-layouts-store-file`;
  PROJECT is the work-space id when tools/work-space runs, else `global`): written 2 s after a change
  (`drgnx-layouts--save-soon`), with the workbench's save, and on exit; read when a frame's project changes
  (`drgnx-layouts--load-project`), keeping only valid arrangements. The workbench's state keeps only `:layout`.
- Tests: `test/unit/layouts-grid-test.el`, `mod-layouts-test.el`, `mod-layouts-persist-test.el`,
  `layouts-eld-test.el`; two windows on two monitors: `test/ui/layouts-presets-gui-test.el`.

## The UI kit (`drgnx-ui-kit.el`)

What every surface that draws a mark or a button shares. It is in core and requires only the registry and the
surfaces (for buttons that run registry commands), so the status bar, the lists and the notices work without the
`ui/face` module.

- `drgnx-face-glyphs` (group `drgnx`; the name is kept so a saved value still applies, and a name a saved value
  lacks comes from the standard table, `drgnx-ui--default-glyphs`) and
  `(drgnx-face-glyph NAME &optional FRAME)`. One glyph per meaning (`close`, `fail`, `stopped`, `dismiss`,
  `unqueue`, `info`, `warn`, `waiting`, …), each `(UNICODE . ASCII)`. Never hard-code a character or a fallback:
  call `drgnx-face-glyph`.
- `(drgnx-ui-ascii-frame-p &optional FRAME)`: a terminal frame whose terminal does not write UTF-8. Tests stub it.
  `drgnx-tty-popups-ascii-p` is an alias.
- Faces `drgnx-status-ok`, `-info`, `-warn`, `-fail` and `-needs-you`. They inherit theme faces only.
- `(drgnx-ui-status SEVERITY &optional TEXT)`: the glyph for `ok`, `info`, `warn`, `fail` or `needs-you` (glyph
  `waiting`), then a space and TEXT, in the status face. The module list and the onboarding steps use it.
- `(drgnx-ui-button LABEL ACTION &key help face where props focus)`: LABEL as a button; FOCUS non-nil draws the
  focus ring around it (`drgnx-ui-button-focus-box`: `drgnx-focus`'s colour, 2 px, rounded under Glitnir), for a
  card's default button. ACTION is a registry id (run
  through `drgnx-surfaces-run`, so `drgnx-surfaces-run-functions` count its use and the key tip shows), else a
  command (`call-interactively`), else a function of no arguments. WHERE is `text` (the default: `mouse-1` and RET,
  `follow-link`), `header-line`, `mode-line` or `tab-line` (`mouse-1` there, through `local-map`). FACE defaults to
  `drgnx-ui-button` (the look's control, `drgnx-control`, in the UI text role; `drgnx-ui-button-primary` for a
  group's main action); HELP is the `help-echo`; PROPS are more text properties. In text the label gets 12 px of room
  at either end and, on a graphical frame, the button's 26 px height (`drgnx-ui-button-pad`): a stretch in the
  button's face, so the text is the label with a space either side. The keymap is built
  once per (ACTION . WHERE) in `drgnx-ui--button-maps`, a table weak on ACTION, so drawing a named action builds
  nothing and a closure's keymaps go with it. `(drgnx-ui-insert-button LABEL ACTION &rest KEYS)` inserts it at point.
- `(drgnx-ui-close-button COMMAND HELP &key where props)`: the `close` glyph in face `drgnx-ui-close` (inherits
  `shadow`) as a button on WHERE (default `header-line`); `mouse-1` runs COMMAND itself, so it gets the click event
  and reads PROPS from the clicked string. One keymap per (COMMAND . WHERE). Build it when a title or row is set,
  never while drawing. The workbench's `drgnx-wb-close-button`, `drgnx-wb-close-glyph` and
  `drgnx-wb-header-with-close` are one-line wrappers over it, and the face `drgnx-wb-close` is an alias of
  `drgnx-ui-close`. No close or unqueue mark is a literal `×`: the Buffers panel's rows, the find bar and the agents
  queue (glyph `unqueue`) draw kit glyphs, so a terminal that is not UTF-8 shows `x`, `x` and `-`.

### Components (`etc/ui/components.eld`)

`etc/ui/components.eld` is the kit's one definition: the state table (rest, hover, pressed, selected,
selected-inactive, focus-visible, disabled; each with its fill, radius, ring, text, semantic face and terminal form)
and one entry per component (variants with defaults, geometry in logical px, a terminal form, a spoken label, colour
bindings). The file's header comment is its schema. Lisp reads it once (`drgnx-ui-kit-components`, `-component`,
`-state`, `-geometry ID VARIANTS`, which resolves `(:by AXIS ...)` cases and `(density KEY)` sizes; nil without
`ui/look`); the kit faces `drgnx-kit-ID[-VALUE...]` are defined at compile time from its colour bindings
(`drgnx-ui-kit-define-faces`), and the hub reads it through the generated `kit_gen.rs` (`docs/develop/design-system.md`,
"Generated code"). Test: `test/unit/ui-kit-test.el`.

### The expansion (`drgnx-ui-kit-expand`, `drgnx-ui-kit-string`)

The hub expands components into rows (`rodd::kit`, `docs/develop/hub.md`, "The kit"); Lisp expands the same
file the same way, for Lisp-drawn chrome only (header, mode and tab lines, the title row, settings, the start page).
The rule both follow: a pad is `floor(logical × scale + 0.5 + 1e-9)` device px per part, a size made of parts (a tree
row's start pad and its indents) the sum of the rounded parts (`drgnx-px`); on a terminal a pad is `:tty :pad`
characters and `:tty :indent` per level, and a glyph takes its terminal form; the runs are the component's kit face
(none where it has none) and the state's face under it, over the component; an action puts `drgnx-action` and
`mouse-face` (`drgnx-hover`) over the component and its `:hit` padding. The conformance fixture
(`test/fixtures/kit/cases.json`, `expected.json`) holds each component at scales 1, 1.25, 1.75 and 2 and on a
terminal (UTF-8 and ASCII); the hub's test writes `expected.json` (`DRGNX_KIT_BLESS=1 cargo test -p rodd --test it
kit_conformance::`, read it before committing) and `drgnx-ui-kit/conformance` checks Lisp against it.
`a11y::every_glyph_has_a_label` reads the same fixture: a clickable span with no word in it, and a row of glyphs with
no word, must carry a `help-echo` label. A status dot without its word is labelled with it; a range bar without the
hub's label is labelled with its variant and state ("schedule at risk", `drgnx-ui-kit--range-words`).
`a11y::hit_areas_are_24px`: every clickable span is 24 px wide or more, its padding carrying the action (a character
counts 8 px); a composer chip's remove target runs from the gap before its mark to the chip's end.

- `(drgnx-ui-kit-expand COMPONENT PROPS SCALE TTY)`: COMPONENT a symbol (`row`), PROPS the hub's `Comp` JSON as a
  plist (`(:c "row" :kind "tree" :depth 2 :twisty t :text "src" :state "selected")`; `:twisty` t open, `:false`
  closed, absent none), TTY nil, t or `ascii`. Returns the hub's row shape: `(:text S :runs [[FROM TO FACE]...] :props
  [[FROM TO NAME VALUE]...] :spaces [[POS W H]...])`.
- `(drgnx-ui-kit-agent-mark SLOT HANDLE WHERE &optional FRAME)`: an agent's handle on the colour of SLOT (1-12), as a
  string for WHERE; `(drgnx-ui-kit-progress KIND VALUE WIDTH WHERE &optional FRAME)`: a `bar` WIDTH logical px wide
  (spaces `drgnx-ui-kit-progress-bar-px` high, the fill then the track, drawn as images by
  `drgnx-ui-kit-bar-display`, which the inserter calls too) or a `ring`, VALUE 0 to 1. Each carries its
  spoken label ("agent H", "N percent") as `help-echo`; `docs/design/components/chips-and-keys.md`.
- `(drgnx-ui-kit-meter SPENT LIMIT UNIT FORECAST STATE SIZE TEXT WHERE &optional WIDTH FRAME)`: a meter (progress of
  kind `meter`), SPENT against LIMIT (nil: no bar) with FORECAST (P50 . P90), in STATE at SIZE (`row`, `card`,
  `wide`), then TEXT as the caller formats it and the state's word; its parts are bar images of the same path
  (`drgnx-ui-kit--bar-faces` gives each face its shape: fill, tick, span, outline).
- `(drgnx-ui-kit-string COMPONENT PROPS WHERE FRAME)`: the same as a propertized string for WHERE, `text`,
  `header-line`, `mode-line` or `tab-line`, at FRAME's scale (or as its terminal draws it). In `text` a pad is
  `(space :width N)` with N = px / `frame-char-width`, canonical characters, so one buffer is right on frames of two
  scales; on a line it is `(space :width (PX))`, the spec made once per width (`drgnx-ui-kit--pads`, bounded by the
  pad widths at the scales seen). Per-row path: positional arguments, no `&key`, no `apply`, no closures; after a
  warm-up a call allocates no vector (`drgnx-ui-kit/row-call-allocates-no-closure`). On a graphical line each run a
  kit face sizes gets the absolute height of that face's type face on `default` (`drgnx-ui-kit--line-sizes`; the type
  face is the binding's `:font`, else the first type face in its `:inherit`): the line's own face lies under the text,
  and drgnx's themes give the header and tab lines the UI font's relative size, so a relative kit size would apply
  twice (the panel tab's text was 25 px for 26 at scale 2), as would a kit face inheriting a standard face with a size
  (Emacs's `tab-line`, 0.9), or a state face above it that inherits `default` under another theme (the code size); the
  size sits right above the run's first face that has one. `drgnx-ui-kit/line-text-scales-once` checks every fixture component on each line, as
  Emacs merges the faces, with and without drgnx's theme.

### Buttons and key hints (Task 12)

- `button` (variants `style` primary, secondary, quiet, danger; `size` md, sm): a label in a rounded box, 26 px tall
  (22 small) with 12 px (8) of room each side and a 1 px ring inside it; its key hint, when it has one, follows the
  label after a 6 px gap, inside the button; a click or RET on the label, the room or the 4 px `:hit` padding at each
  end runs the action. Its faces are `drgnx-kit-button-STYLE` (primary: `button-primary-bg`/`-fg`; secondary: the quiet
  selection's fill and `button-edge`; quiet: no fill, the muted text; danger: `error` on `error-tint`). A button has
  colours of its own, so its state's face is *above* them (a disabled label is dim, a hovered one filled, a focused
  one ringed): the hub's `RowBuilder::face_over` and the first run of the Lisp expansion. `focus-visible` shows only
  after a key event (`drgnx-ui-kit-focus-visible-p`; the constructor draws a rest button after a mouse event).
- `key-hint` (variant `cap` or `menu`): the keys in the code font (`drgnx-code-small`), in a 4 px box
  (`key-hint-edge`) with 5 px each side; `menu` is the text alone (a menu's shortcut column, Task 11). On a terminal
  `[KEYS]` (`menu`: `KEYS`). Its label is "key" and the string constructor's `help-echo` is "key KEYS".
- `(drgnx-ui-kit-button LABEL ACTION STYLE SIZE STATE KEY WHERE)` and `(drgnx-ui-kit-key-hint KEYS VARIANT WHERE)`
  build them as strings for WHERE as `drgnx-ui-kit-string` does. ACTION is a registry id, a command, a function of no
  arguments (all run through the kit action kind `ui-button`, i.e. `drgnx-ui-kit-run`) or `(KIND . ARGS)` of a kit
  action. `drgnx-ui-button` keeps its `&key` signature for callers off per-row paths; its faces `drgnx-ui-button` and
  `drgnx-ui-button-primary` (and `drgnx-button`, `drgnx-keycap`) are aliases of the kit
  faces once `ui/look` is on.
- `question-card` (kind `permission`, `question` or `sign-off`; Task 13) is a block: the hub's `kit::expand_rows`
  (`Comp::QuestionCard { kind, title, body, choices }`, the caller wraps BODY, one row a line) gives a needs-you card's
  rows (head on `drgnx-kit-question-card-head`, body, the choices as kit buttons, the first primary, each with the
  key hint of its `Choice.key` or the kind's); Lisp's `(drgnx-ui-kit-question-card KIND TITLE BODY CHOICES WIDTH)` gives
  the lines (CHOICES `((LABEL KEY ACTION)...)`, ACTION a function of the answer's index, BODY filled to WIDTH). In Lisp a
  bare key on the card answers through the action kind `question` (`y a n` a permission's, `1`...`9` a question's, `y n`
  a sign-off's); a click on its text answers nothing.
- A binding may name `:font` (faces with no colours: the UI or code font): a drgnx theme's spec for a face with
  colours keeps only those of its `:inherit`, while a third-party theme styles it through the whole `:inherit`.

### Section headers and cards (Task 18)

- `section-header` (variant `collapsible` yes/no): 26 px, 6 px each side, the title in the UI font at 12 px, semibold,
  muted (`drgnx-kit-section-header`, with `:attrs (:weight semibold)`); collapsible: the twisty (`chevron-down` open,
  `chevron-right` collapsed, an icon image where the frame draws SVG icons, else its glyph) and a space; an optional
  count after a 4 px gap, drawn as a neutral soft chip (`drgnx-ui-kit--b-chip`, the builder form of the chip; the hub's
  `Comp::Chip` inline). A state's
  face is above it. `(drgnx-ui-kit-section-header TITLE COLLAPSIBLE COLLAPSED COUNT WHERE)`; `drgnx-wb-section-header`
  (the dock sections) is built on it; its accessible text is "TITLE, collapsed|expanded".
- `card` (variants `kind` plain, needs-you, selected; `shape` single, top, mid, bottom): the panel's fill and a ring
  *inside* the line (1 px in `border-strong`, `card-needs-you-edge`; 2 px in `focus` when selected), radius 8 where Glitnir
  draws, open on the sides where the card goes on (top: bottom; mid: top and bottom; bottom: top). One `Comp::Card`
  line is the card's room (8 px each side) around its text; `kit::card_rows(env, kind, rows)` puts the shape's face
  under the runs of each row of a card the hub built; `(drgnx-ui-kit-card-lines LINES KIND WIDTH)` is the Lisp
  chrome's: each row its own box run (text filled to WIDTH, a boxed `(space :align-to)` stretch, an unboxed newline).
  The old `drgnx-card-*` faces are aliases of the plain and selected faces.
- `diff-block` (parts head, hunk, ctx, add, del; code font; add and del on the diff tints): `Comp::DiffBlock { file,
  added, removed, hunks, buttons }` expands to its head row (`expand`: the file, `+N −M`, the buttons as Quiet small kit
  buttons) and, through `expand_rows`, to the whole block (head, each hunk's `@@` row and its numbered lines) in the plain
  card's ring. Lisp: the head row is `drgnx-ui-kit-expand`'s (conformance, buttons included); `(drgnx-ui-kit-diff-block
  FILE ADDED REMOVED HUNKS WIDTH &optional BUTTONS)` is the chrome's whole block, each row its own box run. The old
  `drgnx-agent-panel-added`, `-removed` and `-context` faces are aliases of the add, del and ctx faces.
- `toast` (tone info, warn, error): `Comp::Toast { tone, text, buttons }`: the tone's status dot (running, needs you, error), the
  text on the overlay surface and quiet small kit buttons; `(drgnx-ui-kit-toast TONE TEXT BUTTONS WHERE &optional FRAME)`.
  The notice toasts' buttons (`drgnx-notice-toast--render`) are kit text buttons. `tooltip` (Lisp only, no sheet): the
  overlay surface, 8 px of pad, the UI font; the drgnx theme's `tooltip` face inherits `drgnx-kit-tooltip`, and
  `(drgnx-ui-kit-tooltip-parameters FRAME)` gives the tooltip frame's parameters. `empty-state`: `Comp::EmptyState`
  (text, an optional quiet button), `(drgnx-ui-kit-empty-state TEXT BUTTON WHERE)`, inert (`drgnx-row-inert`).
- Bindings gained `:attrs` (raw face attributes, in the defface and the theme's spec) and `:ring (WIDTH RADIUS OPEN...)`
  (the edge's width, and where Glitnir draws, its radius and open sides; `drgnx-ui-kit-theme-specs` takes a GLITNIR
  flag).

### Tabs and the segmented switch (Task 16)

- `tab` (variant `size` editor, panel): an editor tab is 34 px with 10 px before and 8 px after, the shown tab on the
  editor's surface in the body text's colour (`drgnx-kit-tab-current`; a shown tab of another group muted,
  `drgnx-kit-tab-current-inactive`), the others muted on the row (`drgnx-kit-tab`); a panel tab (an area's tab row) is
  30 px with 9 px each side, the shown one a pill on the quiet selection (`drgnx-kit-tab-panel-current`). The area's
  row is 32 px with the tabs' text in its middle and the `drgnx-border-subtle` hairline on its last pixels, and under
  Glitnir the shown tab's pill is 24 px of it (a box fit to its text, `drgnx-area--tab-row-parts`). Neither is ever
  bold. Its parts: the icon (14 px, an image where the frame draws SVG icons, else its glyph and a space), the
  title, then with a close mark the gap and an 18 px slot: 2 px, the `x` icon (the `close` glyph on a terminal; the
  `dot` glyph, muted, when the file is modified), 2 px. The close mark is hidden (`drgnx-control-hidden`) on a tab
  that is not shown, except on a terminal or under the pointer. The tab's own face is the state face for the shown
  states; other states' faces go above it. Its accessible text is the title (", modified").
- `segmented` (no variants): one 24 px track in a 1 px `border` ring inside its line, radius 6, its items 10 px each
  side, the current one on the quiet selection in the body text's colour (`drgnx-kit-segmented-current`); each item its
  own action, its accessible text "LABEL" or "LABEL, selected".
- On a terminal the themes draw the shown tab and the current item in inverse video and a shown tab of another group
  underlined (the state table's terminal forms; `drgnx-theme--terminal-faces`).
- `(drgnx-ui-kit-tab TITLE SIZE STATE ICON CLOSE WHERE &optional MODIFIED FRAME)` and `(drgnx-ui-kit-segmented ITEMS
  CURRENT WHERE &optional FRAME)` (ITEMS `((LABEL . ACTION)...)`, ACTION as a button's) build them as strings. The
  editor's tab line (`drgnx-chrome--tab`), an area's tab row (`drgnx-area`), the Detail island's title and the Work lens
  bar (`drgnx-work-lens-string`) draw with them; `drgnx-wb-tab*`, `drgnx-chrome-tab`, `-active`, `-current` and the
  `drgnx-work-lens-*` faces are aliases of the kit faces once `ui/look` is on. The action kind `ui-window-button`
  selects the clicked window before it runs its action (a lens item switches the lens of the window it is in).

### The text input (flow Task 22a)

- `text-input` (variants `lines` single, multi and `shape` single, top, mid, bottom, as a card's): the field the
  composer, the paragraph-comment input and the review screen's Request changes draw round their real buffer text. The
  kit draws the frame, the context chips and the placeholder; the text between is the buffer's own and is never drawn
  by the kit. A single field is one 28 px line, a multi-line one at least two text lines (rows in a card's shapes, the
  ring open where the field goes on); 8 px each side, radius 6, a 1 px `border` ring on the editor's surface
  (`drgnx-kit-text-input`, `-multi-top`, `-multi-mid`, `-multi-bottom`). A terminal draws `[ ` and ` ]` round it. The
  focus ring (2 px, inset, `focus`) is the state table's `focus-visible`, shown only after a key event
  (`drgnx-ui-kit-focus-visible-p`); a disabled field is the state table's `disabled`. Its accessible text is the
  placeholder, or "text field" without one.
- Hub: `Comp::TextInput { text, placeholder, lines, chips, focused, state }`, `InputChip { label, tone, remove }`. The
  hub expands it with `expand_rows` (keys `KEY/0`, `KEY/1`...); `expand` draws the first row. On the first row the chips
  come first, each a soft kit chip with a close mark (the Lucide x where icons are drawn, else the `close` glyph); a
  click or RET on the mark runs `remove`, an action of any kind (the composer's is the kit action kind
  `composer-chip-remove`, defined by the composer's module). An empty first row shows the placeholder in the muted role.
- Lisp: `(drgnx-ui-kit-text-input PLACEHOLDER LINES CHIPS WIDTH WHERE &optional FOCUSED FRAME)` returns one
  `(HEAD . TAIL)` per line for the buffer to put before and after its text (a `line-prefix` and an `after-string`, or
  an overlay): HEAD is the left edge and, on the first line, the chips; TAIL stretches to column WIDTH and closes the
  right edge. Both are at canonical-character widths in `text` and px at the frame's scale on a line. CHIPS is
  `((LABEL TONE ACTION)...)`. The first HEAD carries the placeholder as its `drgnx-placeholder` property.
  `drgnx-ui-kit-expand 'text-input` is the first row, equal to the hub's (the conformance fixture has ten cases; the
  hub's other rows are the fixture's `more`).

### Actions and focus-visible

- A component's action is the property `drgnx-action` = `(KIND ARGS...)` (on the wire `[kind, args...]`). Both dress
  functions (`drgnx-view-patch--dress`, `drgnx-view-sja--dress`) and `drgnx-ui-kit-string` put the kind's keymap
  where they put it (`local-map` on a line). `(drgnx-ui-kit-define-action KIND FUNCTION KEYS)` defines a kind
  (FUNCTION gets ARGS; KEYS `((KEY . ARGS-TRANSFORM)...)` more keys of the kind's map), undone with the module that
  defined it (`drgnx-ui-kit-undefine-action`; the registry `drgnx-ui-kit--actions` is in the modules fingerprint).
  `(drgnx-ui-kit-action-map KIND)` is the kind's one map, built once; it inherits `drgnx-ui-kit-action-base-map`
  (clicks on text and on the three lines), which an unknown kind gets. Every key runs `kit-activate`
  (`drgnx-ui-kit-activate`, registered by `ui/look`; RET in the three profiles): it reads the property at point or
  at the click and calls the kind's function; a kind not defined is a `user-error` naming it, never silence.
- `drgnx-ui-kit-focus-visible-p`: t after a key event, nil after a mouse event (spec §7.3), kept by
  `drgnx-ui-kit-focus-mode`, a global minor mode with a named `pre-command-hook` function, on with `ui/look`'s setup
  and off in its teardown.

## Colour library (`core/drgnx-color.el`)

Every colour computation goes through this file: quick help's card, the panel colours derived when a theme loads,
and the contrast lint. It holds no colour literals. Inputs are colour strings Emacs knows (`#rrggbb` is read as
written, never snapped to a terminal's palette); results are `#rrggbb`. A colour a frame does not give (`nil`,
`unspecified-bg`, an unknown name) is `nil`, and each function answers `nil` for it: a theme that leaves a face
unspecified never makes colour code signal.

| Function | Returns |
|---|---|
| `(drgnx-color-rgb COLOR &optional FRAME)` | `(R G B)` floats in 0..1, or `nil` |
| `(drgnx-color-hex RGB)` | `"#rrggbb"` |
| `(drgnx-color-mix A B AMOUNT &optional SPACE)` | AMOUNT (0..1) of the way from A to B; SPACE is `oklab` (default) or `srgb` (per channel in 0..255, rounded half to even) |
| `(drgnx-color-over FG BG ALPHA)` | FG at ALPHA over BG in sRGB, for tints |
| `(drgnx-color-contrast A B)` | the WCAG 2.x ratio, 1..21 |
| `(drgnx-color-solve COLOR TOWARD BG RATIO &optional SPACE)` | the smallest move of COLOR toward TOWARD that reaches RATIO on BG (TOWARD itself when none does) |
| `(drgnx-color-lch L C H)` | OKLCH as `#rrggbb`, clamped to the gamut; `(drgnx-color-oklch COLOR)` is the inverse, `(L C H)` |
| `(drgnx-color-hue-distance A B)` | the OKLCH hue distance in degrees, 0..180 |
| `(drgnx-color-delta-e A B)` | the OKLab distance times 100 |

`drgnx-color-black` and `drgnx-color-white` are black and white as `(R G B)`, named once here for the code that moves
a colour toward one of them (`(drgnx-color-hex drgnx-color-white)`), so no other file spells them.

### Where colours may be written

Colour literals live only in `themes/drgnx-tokens.eld`, the token table of drgnx's three themes. Faces inherit
semantic or standard faces. A colour worked out from a theme at theme change goes only through this library's callers:
`drgnx-look-derive` (`modules/ui/drgnx-look-derive.el`, the one function that derives panel, text and agent colours
for a theme that does not set them), quick help and the adapters' roles.

`drgnx-lint/no-hard-coded-colours` (`test/unit/lint-test.el`) reads every `.el` file under `core/`, `wb/`, `modules/`,
`harness/` and `themes/` with the Lisp reader and fails on a hex string anywhere and on a string after `:foreground`,
`:background`, `:distant-foreground` or `:color` (a face spec's `:box` colour is one). The token table is `.eld`, so
it is not scanned. `test/unit/lint-contrast-test.el` holds the other colour lints: every pair of the look's contrast
bars under drgnx Dark, Light and High Contrast (`drgnx-lint/contrast-own-themes`; the documented exceptions are
disabled text, and status marks on the selection at 3:1), the derived colours under modus-operandi, modus-vivendi,
leuven and a Doom One stand-in (`drgnx-lint/contrast-third-party-themes`), and that no drgnx face's `:inherit` chain
loops under any of the seven (`drgnx-lint/no-face-inheritance-cycles`). A failure names the face pair and the ratio.

## Read and write through drgnx-file

A file drgnx keeps (a config file, a state file, a report) is read and written through `drgnx-file`
(`core/drgnx-file.el`): it takes a lock, writes atomically, backs the file up and refuses to overwrite one it
could not read or one a newer drgnx wrote. Do not call `with-temp-file`, `write-region` or `rename-file`, or read
a file by `insert-file-contents` followed by `read`, in `core/`, `wb/` or `modules/`.
`test/unit/lint-files-test.el` reads those files form by form and fails on such a form (a flagged site is
`(FILE FN WHAT)`; `WHAT` is the function, or `read-site`) unless `test/lint-files-allowed.eld` has a row
`(:file F :fn FN :what WHAT :why "…" :until never)`. Every port of the config-layer plan is done, so every row
is `never` (`drgnx-lint/only-permanent-file-exceptions-remain` fails on any other `:until`), and a row that
matches nothing fails the second test. A row is a site that is not drgnx's own file, and its `:why` starts with
the reason: `"a user's file"`, `"a temporary file"`, `"a directory move"`, `"its own lock protocol"`, `"age
writes it"`, `"a developer tool"` or `"Lisp source"` (a module's source read, never run). A new site is a new row
only when it is one of those; any other file goes through `drgnx-file`.

## Large files: the flag producers check (`core/drgnx-large-file.el`)

A buffer that holds a large file carries the buffer-local flag `drgnx-large-file`: `lean` (the whole file, with the
expensive modes off), `raw` (the whole file, literally) or `chunks` (a part at a time); nil otherwise. It is
permanent-local, so a major-mode change keeps it. The module `editor/large-files` sets it; with the module off it
is never set. The file has no dependencies, so core code and every module require it without loading the module.

A producer (a mode hook, a `find-file-hook` function, a status-bar segment) checks `(drgnx-large-file-p)` and shows
nothing in such a buffer. The predicate is one variable read, safe in redisplay. It takes an optional BUFFER, and
for the current buffer it is also true while `drgnx-large-file--opening` is non-nil: a lean open binds it to `lean`
around the original `find-file-noselect`, so the major mode and its hooks see "large" before the flag is set.
Agents' `fs/read_text_file` serves an open buffer only when it is not a large file and not over
`drgnx-agents-read-max`; otherwise it reads the disk, under the cap.

The producers that check it today: sticky scroll (`drgnx-sticky--maybe`), indent guides (`drgnx-guides--maybe`),
inline blame (`drgnx-blame--maybe`), lang's language server (`drgnx-lang--maybe-eglot`), the gutter's changes
(`extra/hunks`: `drgnx-hunks--maybe` does not turn its mode on for the buffer), the
Outline dock (`drgnx-outline--index`: "This file is too large for an outline", also for a small chunk buffer) and
the status bar (`position` shows `Col N` without the line number, `indent` shows nothing, and the memo's key reads
`tab-width` instead of scanning the first lines). **A new producer that reads or scans the buffer checks the flag
too** and returns early. The callers that visit files bind `drgnx-large-file-open`: Persist (`drgnx-persist--visit`)
and layouts (`drgnx-layouts--visit`, through Persist's) bind `auto`; Replace's two visits and AI apply-hunk bind `whole`; the agent
edit review sets it to `whole` in its diff buffer, where diff-mode visits the copy. They keep their
`(large-file-warning-threshold nil)`: with the module off, Emacs's own question would come back at start.
A caller that needs the whole file's lines and columns also checks the buffer it is handed: the door reuses an open
buffer as it is, and a chunk buffer holds a part of the file, a raw one undecoded bytes. Replace
(`drgnx-replace--partial`) skips every match of a file open in chunks or raw with a reason, and its Show says so
instead of marking a position. The face module's line numbers (`drgnx-face--numbers-wanted-p`) skip lean and raw
buffers.

A caller that visits a file says what it needs if the file is large by binding `drgnx-large-file-open`: `auto`
(never ask: the remembered answer, else chunks), `whole` (the whole file, lean, never ask) or nil (decided by
context). A buffer whose commands visit files can set it buffer-locally (`setq-local`); the module reads it in the
caller's buffer. A file that only binds it, without requiring `drgnx-large-file`, declares
`(defvar drgnx-large-file-open)` so that a lexical-binding `let` binds it dynamically.

**The door** (`modules/editor/drgnx-large-files.el`) is one named around-advice on `find-file-noselect`. It lets a
visit through unchanged when RAWFILE is given, the name has wildcards, a buffer already visits the file, the file is
missing, a directory or unreadable, or its size on disk is at or below `:ask-above` (one `file-attributes`, one
`drgnx-config-get` of large-files.eld and, for a local file, one `locate-dominating-file`, plus one
`drgnx-config-get` of the project's file when there is one). The header line shows the size the door read (the
dynamically bound `drgnx-large-files--door-size`), without a second stat. Above it, `drgnx-large-files--decide`
picks the mode. Only a command the user gave asks (`read-multiple-choice`, never a dialog box): `this-command` is
set, `drgnx-guard-automatic-p`, `inhibit-interaction` and `non-essential` (a preview from `post-command-hook`) are
nil and the caller bound no `drgnx-large-file-open`.
The answer is remembered for the session. Every other open takes the remembered answer, else chunks (raw without
the chunks module, `drgnx-large-files-chunk-open-function` nil). A second advice, on `server-execute`, binds
`drgnx-large-file-open`: `whole` for a client that waits for its files (`drgnx open --wait`), `auto` for every
other request, the `-e (drgnx-session-open-file …)` forms of `drgnx -t` included. An open buffer of a request's
file whose file changed on disk is the core's (`drgnx-session-open-unasked`, [opening.md](../guide/opening.md#how-it-works)): reverted
unasked when unmodified, left with a note when modified, with the module on or off. The module adds one step, on
`drgnx-session-before-open-functions` (`drgnx-large-files--reopen-grown`): an unmodified normal buffer whose file
grew past `:ask-above` is killed first, so the request's visit comes through the door again (chunks, else raw; lean
for `--wait`) instead of reading the whole file into a normal buffer. A buffer a waiting client holds
(`server-buffer-clients`) is reverted instead and turns lean after the revert. Lean and raw buffers are reverted by
the core like any other. Quit is a `user-error`; the door always returns a buffer. A
raw buffer is reused with RAWFILE t, whatever the file's size now, because without it Emacs itself would ask to
revisit the file normally, a timer's open included.

**Lean** is `drgnx-large-file-mode`. While a lean open runs, `drgnx-large-file--opening` makes the predicate true,
`treesit-max-buffer-size` is below the size (a `*-ts-mode` starts no parser, and its warning is suppressed) and a
`:before-while` advice makes `eglot-ensure` a no-op. A revert runs the major mode again (`after-find-file` calls
`normal-mode`): an around-advice on `normal-mode` binds the same size limit in a lean or raw buffer, so a buffer
that stays large across a revert gets no parser either. The sweep, in `find-file-hook` at depth -90, turns the mode on
for a large file, or for a buffer whose text is above `:ask-above` (a compressed file that expands), never for a
chunk buffer. The mode turns
off every mode of `so-long-minor-modes` that is on (the module adds indent-bars, blame, sticky and the change marks'
mode to that one list), deletes the buffer's tree-sitter parsers and ends eglot's management (a buffer that turns
lean on a revert kept them: auto-revert keeps the modes), then undo and auto-save. A raw visit (`find-file-noselect` with RAWFILE) runs no
`find-file-hook`, so the door runs the sweep itself. A major mode changed by hand (`M-x text-mode`) resets the
minor modes but keeps the flag: `after-change-major-mode-hook`, at depth 90 (after the global modes' turn-on), turns
the mode on again in a lean or raw buffer. An `after-revert-hook` follows the size across `:ask-above`
without a question: a lean buffer at or below it turns lean off and runs `normal-mode` again (only safe local
variables: `drgnx-large-files--never-query` maps every `enable-local-variables` value that may query to `:safe`), a normal one above it turns lean; raw and chunk buffers stay. Before the revert reads a lean or raw
buffer's file, a `before-revert-hook` makes the buffer's record of the file's time current
(`set-visited-file-modtime`): Emacs 31.1 truncates a buffer whose file shrank to a prefix of its text (a file read
without decoding, as raw is) with a change that asks `ask-user-about-supersession-threat` while that record is
stale, and an auto-revert from a timer must not ask. `global-so-long-mode` is on. The
teardown turns lean off in lean and raw buffers but does not re-run their major modes, and says so.

**Chunks** are a second module, `editor/large-files-chunks` (`modules/editor/drgnx-large-files-chunks.el`,
`:packages '(vlf)`), so that `editor/large-files` needs no package and CI tests it without vlf. Its setup sets
`drgnx-large-files-chunk-open-function` to `drgnx-large-files-chunks-open` (`drgnx-module-set`). vlf 1.7.2's `vlf`
selects the buffer it builds, so the function builds the buffer the same way and selects nothing:
`generate-new-buffer`, `set-visited-file-name` (it runs the major mode on the still empty buffer; the flag is set
first, so the producers stay quiet), `set-buffer-modified-p` nil, `vlf-mode`. `vlf-batch-size` is `:chunk-size`,
and vlf's batch-size tuning is off in the buffer, so a chunk always holds that much. vlf runs no `find-file-hook`,
so the lean sweep never sees a chunk buffer: undo stays on, and auto-save is turned off. The buffer-local
`auto-save-visited-mode` is nil (set again after a major-mode change), so the user's `auto-save-visited-mode` timer
never saves a chunk: vlf's save asks when the size changed. A chunk buffer's visited time stays unknown, so it never
auto-reverts and its chunk total stays as it was at the open. `vlf-setup` is never
loaded (its advice asks a question of its own). `drgnx-large-files-chunks-position` gives `(N . TOTAL)`, counted
the way vlf's mode line counts. The module's teardown leaves chunk buffers as they are.

**Switching, the header and the segment.** `drgnx-large-files--switch` refuses a modified buffer (`user-error`),
remembers the new mode, kills the buffer, visits the file again under `(drgnx-large-file-open 'auto)` (the remembered
mode wins) and shows the new buffer in the windows that showed the old one. Large File: Open in Chunks, Open Whole
(lean) and Open Raw call it; each command's `:when` offers it only in a large file's buffer in another mode (chunks
only when they can be built). `drgnx-large-files--header-refresh` builds the header text once, when the mode turns on
or a chunk buffer is built, into the buffer-local `drgnx-large-files--header` (`risky-local-variable`, so its button
properties show) with the size text cached beside it. The header line shows that variable: as
`drgnx-chrome-header-tail` after the breadcrumb when the workbench's chrome is on, else as the buffer's
`header-line-format`. A button's `local-map` runs `drgnx-large-files--header-click` on `[header-line mouse-1]`.
A major-mode change resets both, and `after-change-major-mode-hook` builds them again. The status-bar segment
`large-file` reads only the flag, the cached size and the chunk position. It is defined by
`(eval-after-load 'drgnx-statusbar (drgnx-modules-with-owner …))` and put before `position` with
`drgnx-module-set`; both record their undo, so turning the module off takes the segment and its place away. The
module's teardown removes the header from chunk buffers.

## The workbench state store (`wb/drgnx-state.el`, `core/drgnx-frame-kind.el`)

One observed answer for "which windows, panes and frames are there". The store keeps one record per workbench
frame, a cache of Emacs's window tree. It has one writer, the observer, which only looks: it never splits, deletes,
resizes or selects a window, and never sets a window or frame parameter. Readers ask the store instead of walking
windows or keeping their own copy (an MRU window, a visibility flag, a frame kind, "the edges I saw last").

**What a frame is.** `(drgnx-state-frame-kind FRAME)` is the one classifier: `child` (it has a parent: posframes,
quick help's card, Emacs 31's terminal child frames), `initial` (the initial terminal's frame: a daemon's, or a GUI
Emacs's before its first frame; in batch Emacs that frame is `tty`, so batch tests have a workbench frame),
`other` (a minibuffer-only frame), `gui`, else `tty`; nil for a dead frame. `drgnx-state-workbench-frame-p` is
non-nil for `gui` and `tty`; only those frames get a record. The frame roles (`wb/drgnx-frames.el`) ask it:
`drgnx-frames--workbench-p` is that and `frame-visible-p`, `drgnx-frames--candidate-p` the same with a role other than
`editor`; `drgnx-session--windows` lists the visible workbench frames; `drgnx-first-gui-frame-hook` runs when a frame's
kind is `gui` (the `core/` files require only `drgnx-frame-kind`); `drgnx-session-open-folder` raises the
graphical window when the selected frame is `gui` or `initial`. A minibuffer-only frame is `other`, so it no longer
counts as a window for `drgnx-session--windows`. The writers of `drgnx-frame-role`
(`drgnx-frames-mark-main`, `drgnx-frames--deleted`, `drgnx-frames--first-gui`) and of `drgnx-monitor`
(`drgnx-monitors--write`) call `drgnx-state-sync` on the frame after writing.
No other library compares a terminal's name with `"initial_terminal"` or asks `frame-parent` to tell a child
frame: the terminal modules (layout, frames, popups, fallback layer), the face and the start page ask the
classifier (`(eq (drgnx-state-frame-kind frame) 'tty)`, `'child`). `drgnx-lint/one-frame-classifier` fails on a
second place; its list of libraries not yet moved can only shrink.

**A frame's record** holds its kind, its `drgnx-frame-role` (copied), whether it is visible (`t`, `icon`, nil), its
size (text columns and lines, pixel width and height), its `drgnx-monitor` (copied), its selected window, its MRU
editor window, its windows and the pane kinds that show. **A window's record** holds the window, its role, the pane
kind it shows (or nil), its buffer, its pixel edges (left, top, width, height) and whether it is dedicated. Windows
are in `window-list` order from the frame's first window. The records are internal; use the reads below.

**Roles come from one table.** `(drgnx-state-define-role ROLE :chrome C)` defines a non-editor role, the value of
the `drgnx-role` window parameter; `C` is what the chrome draws for it: `dock`, `area`, `lane` or nil
(`drgnx-state-role-chrome`). Built in (core, defined at load): `dock` (dock), `panel` and `right` (area), `popup`
(lane). A module defines its own roles in its setup: the definition records its undo ("state role ROLE"), which
puts the previous definition back or removes the role, only while the role is still the one defined there; two
modules may be torn down in either order (`drgnx-module--claim`). `drgnx-state-undefine-role` removes one. A
window's role, in this order: a `drgnx-popup` parameter (a popup lane, also the panel a popup borrowed) → `popup`;
a `drgnx-role` in the table → that role; a side window → `side` (a package's own); else `editor`; the minibuffer has
none. A `drgnx-role` nobody defined counts as an editor window — define the role.

**Pane kinds.** A dock window shows its `drgnx-section`; an area window (a role with chrome `area`, named like the
area) shows its front tab (the frame's `drgnx-wb-areas`, as `drgnx-wb-area-tab`); an editor window shows its
`drgnx-layouts-pane`, or the editor-home kind whose last buffer on that frame it shows (`drgnx-pane--last`). A
popup lane shows no kind (the panel's tab is hidden while a popup borrows it).

**The MRU editor, per frame:** the frame's selected window if it is an editor window; else the frame's previous
editor while it is still an editor window there; else the editor window with the highest `window-use-time`; else
nil. `window-use-time` alone is not trusted: a package's `select-window` without NORECORD bumps a window the user
never chose. `(drgnx-state-use-editor WINDOW :by BY)` makes WINDOW its frame's editor without selecting it (the
dock's "open in the editor" target). While a non-editor window (the dock) is selected, the choice holds as long as
WINDOW lives. While an editor window is selected, it holds only until the record is next taken anew: any change to
the frame's windows (a selection, a buffer, a split, a resize) makes the selected editor window the editor again.
A window that is not an editor → nil; so is a window whose frame has no record yet while an observation runs.

**Reads**, each nil for a dead window or frame, all from the records: `drgnx-state-editor-window`,
`drgnx-state-selected-window` (FRAME optional, default the selected frame), `drgnx-state-frames` (oldest first,
optionally of one kind), `drgnx-state-main-frame` (the oldest recorded frame whose role is `main`;
`drgnx-frames-mark-main` stays the writer), `drgnx-state-windows FRAME ROLE`, `drgnx-state-window-role` (a window
not observed yet is classified live), `drgnx-state-edges`, `drgnx-state-pane-window KIND FRAME`,
`drgnx-state-pane-shown-p KIND FRAME` (shown on a visible frame), `drgnx-state-shown-kinds` (whatever the frame's
visibility), `drgnx-state-frame-size` (`(:cols :lines :width :height)`).

**When the records are taken.** `drgnx-state--observe FRAME` first compares the record with the live frame in place
— size, visibility, selected window and, per window in order, identity, buffer, role, edges, dedication and pane
kind (a dock's section, an editor's layouts pane or editor kind; an area's front tab only through its buffer) —
allocating nothing (about 3.5 µs on a 7-window frame, byte-compiled). A frame it has a record of is not classified
again (only its parent and its life can change, and `terminal-name` makes a string). Only on a difference does it
take the record anew. A frame that has just become the selected frame, with its windows unchanged, keeps its record
and emits `selected-changed` (Events, below). Only the mode's hooks see a frame switch: a sync or a write may run
inside `with-selected-frame` (a restore per frame), and the frame it selects for a moment is not the user's. Every record replaced, by an observation or by
`drgnx-state-use-editor`, goes through one internal function, `drgnx-state--put`; records are never changed in
place. While it runs, a change made meanwhile
waits for the next observation. `drgnx-state-mode` (global; `core/workbench` turns
it on) runs it from five named functions: the default value of `window-state-change-functions` (any change from
any source, before the frame is drawn), `post-command-hook` at depth −90 (the selected frame, even when redisplay
is skipped), `pre-command-hook` (only notes that a command runs), `after-make-frame-functions` and
`delete-frame-functions` (the record goes). On, it observes every live workbench frame, oldest first; off, the
records go. Records live in a table weak on the frame. Observation binds `inhibit-interaction`; an error lands in
`drgnx-signal-errors` and is never raised.

**`drgnx-state-sync`.** `(drgnx-state-sync &optional FRAME)` observes FRAME now and returns a copy of its record
(nil for a frame that is not a workbench frame); the lists inside it are the store's and read-only. Call it when code changes windows and reads the store in the same breath (a
timer that shows a pane and then asks for its window), and after setting `drgnx-frame-role` or `drgnx-monitor`:
setting a frame parameter is no window change, and only `drgnx-state-sync` compares those two — `frame-parameter`
copies every parameter of the frame to read one of ours, too much for every command. Batch Emacs has no
redisplay: batch tests call `drgnx-state-sync`. Writes run inside `(drgnx-state-with-write (FRAME BY) BODY…)`:
`drgnx-state--writing` is `(:by BY)` while BODY runs, and FRAME is observed at the end. BY defaults to
`drgnx-state-default-by`: `user` inside a command, `auto` outside.

**Events.** `(drgnx-state-subscribe EVENT FN :lane LANE)` calls FN with a plist when EVENT happens;
`drgnx-state-unsubscribe` stops it. FN is a named function: a lambda is refused, so it can be removed and named in
reports. Each (EVENT FN) pair is subscribed once; subscribing it on the other lane moves it. Called from a module's
setup, the subscription records its undo, "state subscription EVENT FN". The undo removes FN only if it was not
subscribed before, and only while it is still on that lane; two modules may be torn down in either order
(`drgnx-module--claim`). The events are diffed where a record is replaced (`drgnx-state--put`, after the new record
is stored), so an observation and `drgnx-state-use-editor` both emit them. An event nobody subscribes to is not
computed. In one observation they go out in this order; `frame-removed` comes on its own:

| Event | When | Data |
|---|---|---|
| `frame-added` | a `gui` or `tty` frame is first recorded | `:frame :kind` |
| `frame-kind` | its kind, `drgnx-frame-role` or `drgnx-monitor` changed (seen at `drgnx-state-sync`) | `:frame :old :new`, each `(:kind :role :monitor)` |
| `frame-resized` | its text columns or lines, or its pixel size, changed | `:frame :old :new`, each `(:cols :lines :width :height)` |
| `frame-visibility` | its `frame-visible-p` changed: iconified, made invisible, shown again (no window changes) | `:frame :old :new`, each `t`, `icon` or nil |
| `windows-changed` | a window came or went, or shows another buffer or role | `:frame :windows` |
| `groups-changed` | editor windows came or went | `:frame :added :removed` |
| `pane-hidden` | a pane kind stopped showing in a window: its window went, an area's front tab changed, a dock shows another section | `:frame :kind :window :cause :by` |
| `pane-shown` | a pane kind started showing in a window (a kind moved to a new window is hidden, then shown) | `:frame :kind :window :cause :by` |
| `pane-resized` | the edges of a pane's window or an editor window changed | `:frame :window :kind :old :new :cause :by` (edges `(LEFT TOP WIDTH HEIGHT)`) |
| `selected-changed` | the frame's selected window changed, or the frame became the selected frame | `:frame :window :old-window :old-frame` |
| `editor-changed` | the frame's MRU editor window, or its buffer, changed (`C-x o` between two windows of one buffer too) | `:frame :window :buffer :old-window :old-buffer` |
| `frame-removed` | the frame's record went (`delete-frame-functions`, or it is no workbench frame any more); the frame is still live | `:frame` |

A frame's first record emits `frame-added`, then everything it shows as new: `windows-changed`, `groups-changed`,
`pane-shown`, `selected-changed`, `editor-changed`.

**`:cause` and `:by`** say who changed a pane. `write` with `:by` from the write (`user`, `auto`, `layout`,
`restore`, `teardown`, `other`; `drgnx-state-with-write`). `user` with `:by user`: a command in
`drgnx-state-user-resize-commands` (a user option), or any step of a mouse drag on a divider (Emacs runs the steps as commands of a transient
map, `this-command` is a closure, and `track-mouse` is `dragging`). Else `other` with `:by` nil: Emacs fitting a popup, the minibuffer growing, the
window manager resizing the frame, a package.

**Two lanes.** `now` (`:lane 'now`) calls FN inside the observation, possibly during redisplay, before the frame
is drawn: for cheap reactions only. It may update a mode line, set a window parameter (chrome), start or cancel a
timer, or choose the editor (`drgnx-state-use-editor`, which emits its own `editor-changed`). It never moves a
window, scans buffers or calls a process. A change it makes waits for the next observation, and the jank guard
counts a window it moves. `idle` (the default) queues the call: one per FN, event, frame and kind (the data's
`:kind`), with the last data. The bus's idle flush (`drgnx-signal--flush`, `drgnx-signal-delay`, 0.05 s) makes
them, oldest first, after observing the selected frame; the store has no timer of its own. The handler reads the
records then. Every call binds `inhibit-interaction`, so a subscriber that prompts gets an error.
An error is a `warn` event (`drgnx-state--error`: source `store` here, `bus` for `drgnx-signal--call`, which runs FN
inside `drgnx-automatic`) keyed `(EVENT . FN)`, text `"EVENT FN: message"`, and is mirrored in `drgnx-signal-errors`
(newest first, at most 20; kept one release for its tests), never raised.
Subscribers of one event run in subscription order.

The Work space's map is such a consumer ([work-space.md](work-space.md)): `windows-changed` tells the hub which maps
a window shows (`drgnx-work-space-sync-shown`), so a hidden map draws nothing and gets no deltas. Whether a buffer
shows is `drgnx-view-shown-p`: a window the store recorded on a visible frame shows it.

**The fixture** (`test/fixtures/state-fixture.el`): `(drgnx-test-with-state BODY…)` runs BODY with a fresh store
and bus and the store's hooks off. It saves every bound variable listed in `drgnx-state-test--variables` (the
store's tables, its subscribers and idle queue, `drgnx-signal--subscribers`, `--state`, `--posted`, `--timer`,
`--editor`, `--switched`, `drgnx-signal-errors`) and restores them with `set` afterwards, never `let`; timers are
cancelled on the way in and out, and `global-minor-modes` lists `drgnx-state-mode` again only if it did before (a
mode turned on inside and restored by value would stay listed, and a module recorder that later sees the mode turned
on would push no undo for it). A batch test delivers the idle lane by calling `drgnx-signal--flush` (or only
`drgnx-state--deliver-idle`). A task that adds store or bus state adds its variable there. `(drgnx-test-use-editor
WINDOW)` makes WINDOW the MRU editor through `drgnx-state-use-editor`. Tests never set bus internals by hand. Tests: `test/unit/wb-state-test.el`, `test/unit/wb-state-events-test.el`
(one per event, the lanes, `:cause`); the terminal tier's `test/tty/state-test.el` (a split made by a timer is seen
with no command run; two clients: per-frame editors, a resized terminal); the GUI tier's `test/ui/state-ui-test.el`
(with `now` subscribers on, splits, `C-x o`, a popup and a frame resize leave no jank-guard entry from the store; a
minibuffer-only frame is no workbench frame).

**The status bar** (`modules/ui/drgnx-statusbar.el`) is a `now` subscriber of `editor-changed`
(`drgnx-statusbar--editor-changed`: one `(force-mode-line-update t)`), so the full and the compact bar trade places
on the first redraw, `C-x o` between two windows of one buffer included, in every frame. `drgnx-statusbar--mru-editor-p`
is `(eq W (drgnx-state-editor-window (window-frame W)))` and `drgnx-statusbar-source-window` falls back to
`drgnx-state-editor-window`; the bar keeps no window of its own and posts nothing to the bus. Its post-command check
compares the buffer, its major mode, point, change tick and mark only, and point only where the buffer's bar shows the
position (`drgnx-statusbar--wanted-p`, worked out once per buffer and mode): a move in the Work map, Magit or help asks
for no redraw, which laid out the bar again for nothing (about 800 objects a map key, 2026-11-12). Its git read stays on the bus's idle `editor-changed`. Its
debounced refresh is the layer timer `statusbar-refresh` (`drgnx-timer-soon`, owner `:core`, cancelled when the mode
turns off); a slow entry of another package is refreshed by `statusbar-misc-slow` (owner `ui/face`; "Memo clients"
above). Each window's bar is the memo `statusbar-bar` on six epochs, which `drgnx-statusbar-setup` activates. Tests: `drgnx-statusbar/` in `test/unit/mod-statusbar-test.el`; `drgnx-statusbar-ui/` in
`test/ui/statusbar-state-ui-test.el`.

### Intent (`wb/drgnx-state-intent.el`)

The snapshot says what is on screen; **intent** says what was asked, and by whom, per frame: the size a pane comes
back at, an area's front tab, the sidebar's view. It is readable data only (symbols and numbers). Until the grid
(B3) it has no storage of its own: the accessors read and write today's frame parameters, so nothing is stored
twice and the saved workbench (`workbench.eld`) does not change.

| `(drgnx-state-intent FRAME KEY SUBKEY)` | Answer | Home until B3 |
|---|---|---|
| `:sizes` `left` | `(:px N :by BY)` | `drgnx-wb-dock-px` |
| `:sizes` `bottom` (also `panel`) | `(:px N :by BY)` | `drgnx-wb-panel-px` |
| `:sizes` `right` | `(:px N :by BY)` | `drgnx-wb-right-px` |
| `:front` AREA | the tab in front | the area's `:tab` in `drgnx-wb-areas` |
| `:view` | the sidebar's view, also one no module defines now | `drgnx-wb-view` |
| `:layout`, `:previous`, `:zen-return` | read-only until B10 | `drgnx-layouts-current`, `-previous`, `-zen-return` |
| `:arrangement` | what a tile shown full size goes back to, `(ID . TREE)`; read-only (full size writes it) | `drgnx-grid-full` |
| `:places` | nil until the grid | — |

Without SUBKEY, `:sizes` and `:front` answer an alist of every home or area. FRAME nil is the selected frame.

`(drgnx-state-note-intent FRAME KEY SUBKEY VALUE :by BY)` writes VALUE to the home (a size as N or `(:px N)`) and
records BY in the frame parameter `drgnx-intent-by`, an alist `((KEY . SUBKEY) . BY)`, newest first, at most 64
entries (the oldest goes); entries of kinds or areas no module defines now are kept. BY nil is the running write's,
else `drgnx-state-default-by`. It returns non-nil when it wrote. **A size you chose wins:** a `user` size is replaced
only by `user` or `restore` — not by `auto` (a hidden panel that a popup squeezed), `layout`, `teardown` or `other`.
A `restore` replaces anything and counts as `user` afterwards (a size restored after a restart is still yours). The
front tab and the view are what shows until the grid, so every write of them lands and only records who asked.
`:layout` and the others answer nil (not written). The writers today: `drgnx-pane-resize`; hiding the dock
(`drgnx-wb-hide-sidebar`, a view swap), the panel or the right dock (`drgnx-wb-area-hide`) notes the size `:by auto`;
`drgnx-wb-show-view` notes `:view`; a pane kind shown in an area notes `:front`; a layout notes its sizes `:by
layout`. B3 folds the homes and `drgnx-intent-by` into one frame parameter, `drgnx-intent`.

**A size you set by hand is intent.** `drgnx-state-intent--user-resized` is an `idle` subscriber of `pane-resized`,
subscribed in `core/workbench`'s setup (so teardown unsubscribes it). For an event with `:cause user` (a divider drag,
`enlarge-window`; `drgnx-state-user-resize-commands`) on a window of role `dock`, `panel` or `right`, and a change along
the dimension that home has (width for the docks, height for the panel), it notes `:sizes HOME (:px N) :by user` and
marks `window-preserve-size` on that window — a window parameter, nothing moves — so a later frame resize (the window
manager) does not take the size back. A write (`:cause write`, the event's `:by` says who), a popup squeezing the panel
and every other resize are not the user's and note nothing. Until B3 only sizes are protected. B3 carries this into
the grid's R4. Tests: `test/unit/wb-state-intent-test.el`; `test/ui/state-intent-ui-test.el` (a dragged dock keeps its
width when the frame resizes).

## Tests

Batch: `test/unit/core-*-test.el`. The batch runner (`harness/run-ert.el`) gives the suite a temp HOME and drgnx
dirs, and unsets the provider keys (`OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`,
`OPENAI_API_KEY`): no test reaches a paid model. In a session: `test/live/drgnx-boot-test.el` boots `config=drgnx` and checks
the registry, the guard (a `y-or-n-p` from a timer signals), the palette (`C-S-p`), the key sheet (F1) and the
module report. Scenarios run against drgnx with `bin/drgnx test --scenario`; the workbench ones skip until M3.

## Testing: time, waits and processes

A test never waits in real time for a timer, and a machine under load cannot fail a correctness test. Load the clock
fixture the way the other fixtures are loaded: `(load (expand-file-name "test/fixtures/clock-fixture" drgnx-dir) nil t)`.
Its API and examples are in [harness.md](harness.md), "Virtual time"; this is what it guarantees.

**The clock.** `drgnx-test-with-clock` runs its body with `timer-list` and `timer-idle-list` bound to nil, so every
timer the body starts, whoever starts it, lands in lists of its own. `float-time` and `current-time` without an argument
return the real time at entry plus the virtual seconds so far (timestamps stay plausible); with an argument they are
Emacs's own. `drgnx-test-clock-now` is the virtual seconds so far (0.0 at entry). Where Nidhogg's test clock is available
the body runs on it, else on advice; the guarantees here hold on both, and [harness.md](harness.md#virtual-time) lists
what differs.

**What moves time.** Only these, on the default manual clock (with `:auto t`, on Nidhogg's clock, any wait does):

- `drgnx-test-advance` runs the wall timers due within its argument in due order, repeats included, and
  `drgnx-test-idle` is one idle pause (`current-idle-time` is the pause so far, `input-pending-p` turns t at
  `:input-at` and the pause ends there);
- `sleep-for` and `sit-for` move it by their argument and run the timers that come due; process output is then looked
  at once with a zero wait. `sit-for` returns nil only when simulated input is pending, and simulated input ends it
  early;
- a timed `accept-process-output` (SECONDS or MILLISEC above 0) moves it by its timeout, never by how long a real
  wait took: output already there is taken with a zero-length look and time stays put; else time moves by the whole
  timeout, the due timers run, and output is looked at again. Only a wait on a real child (a live process of type
  `real`: the process waited on, or any one when none is named) waits for real, up to the timeout, and then moves time
  by the timeout when nothing came. A pipe or a socket (a scripted peer) is no real child. With no timeout, or one of
  0, the call is Emacs's own and time does not move. A test that must wait for a real process (a killed one to be reaped) while the clock stays put polls with the
  original, `(funcall drgnx-test--accept nil 0.02)`: on a loaded runner the advised wait would run the timers the
  test means to step through itself (`test/unit/acp-test.el`).

A polling loop with a `float-time` deadline therefore ends at once under virtual time; a test that polls a real
process keeps a realistic deadline. More than `drgnx-test-clock-max-runs` (10000) timer runs in one
`drgnx-test-advance` is an error (a timer that re-arms with no delay).

**The guard.** Only on the advice (macOS, which has no `/proc` for Nidhogg's test clock), where a wall timer is
stamped by Emacs from the real clock. While the fixture is active a `:before` advice on
`timer--activate` moves such a timer to the virtual due time plus `drgnx-test-clock-horizon` (10^6 s), so C's timer
check never finds it ripe during a real wait: a real wait fires no virtual timer. A timer is due at virtual *v* + *d*
when it was made at *v* with delay *d*, also after an advance. A re-armed repeat is already in that era and is left
alone. Give timers delays, not absolute times computed from `float-time`: such a time reads as a real stamp.

**The end.** A timer still pending in the body's own lists when the body ends fails the test
(`timers still pending at the end of drgnx-test-with-clock`), named by `(KEY OWNER KIND)` for the timer layer's
timers (`drgnx-timer-pending`), then by function; `:allow-pending t` cancels them quietly. A layer timer started before
the body (its timer is on the real list) is not the body's and fails nothing. `drgnx-timer-reset` runs either way.
Emacs's own `undo-auto--boundary-timer` is dropped first: it is never the body's. Nesting is an error.

**The timer layer.** When `drgnx-timer--now` is defined at entry, the layer's three seams (`drgnx-timer--now`,
`drgnx-timer--idle-time`, `drgnx-timer--input-pending-p`) follow the same clock, pause and input. Require the timer
layer before the fixture: loading it inside the body is an error (the fixture could not unbind its seams on exit).

**What stays real on the advice.** `time-since`, `(time-subtract nil …)` and `format-time-string` with no time read the
real clock; a test of code that uses them uses real time.

**Native trampolines.** Advising a primitive compiles a native trampoline for it. The fixture advises
`float-time`, `current-time`, `current-idle-time`, `input-pending-p`, `sleep-for` and `accept-process-output` (and
`sit-for`), and warms all of them on either clock, so a run's eln directory holds the same on both; the batch runner
sends the trampolines to the run's eln directory (`DRGNX_TEST_ELN_DIR`), never to `~`
(the test `drgnx-test-clock/trampolines-land-in-the-runs-eln-dir` checks it).

### Waits (`test/fixtures/wait-fixture.el`)

A test that waits for real asynchronous work (a process, its filter or sentinel) calls
`(drgnx-test-wait PRED &key (secs 30) what)` and nothing else: no hand-rolled `accept-process-output` loops. It
returns PRED's first non-nil value, polling with `(accept-process-output nil 0.02)` against real time. Under
`(drgnx-test-with-clock (:auto t) …)` on Nidhogg's clock it waits instead for PRED or for idleness, stopping at each
timer; when nothing can run and nothing is left to wait for it fails at once, with the clock's state under `:clock`.

- **The deadline is generous.** It is SECS times `(drgnx-uitest-settle-scale)` (the load per core, or
  `DRGNX_UITEST_SETTLE_SCALE`) and only bounds a failure; a pass costs what the work costs. A correctness test
  therefore never fails because the machine is loaded.
- **A timeout says what was live.** It signals `ert-test-failed` with
  `(:waited-for WHAT :secs S :last-value V :processes ((NAME STATUS)…) :timers (FUNCTION…))`, so the failure names what
  the test waited for, PRED's last value, the live processes and the pending timers. Pass `:what`.
- **Wait on a done flag.** Have the sentinel (or filter) set `(process-put p :done t)` and wait for
  `(process-get p :done)`. `process-live-p` turns nil before the sentinel has run, so a wait on it races the
  sentinel (M3b-19). `drgnx-lint/test-waits-read-a-done-flag-not-process-live-p` fails for any `drgnx-test-wait`
  under `test/` whose PRED mentions `process-live-p`, and for a call of a file's own wrapper of it (a function that
  calls `drgnx-test-wait`, or another such wrapper) that waits for `(not (process-live-p P))`.
- **A chain of timers runs back to back.** One `accept-process-output` runs one link of a chain of zero-delay
  timers (a view drawing in slices) however long it waits, so while a timer is due the wait polls without a timeout.
  A 20 ms poll per link starved the Search view's 10,100 rows (a GUI test of the Search view's old path, since removed).
- **A wait for a frame.** A GUI test waits for what the frame shows with
  `(drgnx-test-wait-presented &key frame value (frames 2) (secs 30))`, never a short pause after `redisplay`. Each
  sample redisplays and takes `drgnx-uitest-snapshot`: `glitnir-snapshot` presents what was drawn, forces a paint and
  returns what that paint committed, so a sample is one trip through the compositor, which answers a size or a map in
  order with those paints. The wait ends when FRAMES samples in a row are the same (the picture, or VALUE's result for
  a state the picture does not show) and, on the native shell, `nhwl-presenter-stats` shows every request gone out
  (its `:presented` has reached its `:published`). Not a count of commits since the last wait: a packet merged into
  one still waiting owes no commit of its own, so under a compositor that answered no frame callback (KWin with no
  render device) that count settled on a picture that never went out. A paint that does not come within the primitive's 1 s is the next try; a timeout fails the test. Do
  not use it across a count of draws: the samples are paints. A row with a popup that has no parent (mini-frame detaches
  its frame) passes FRAME, since `drgnx-uitest-root-frame` can find that popup. A frame deleted before or during the
  wait never presents, so the wait fails at its next look with `:dead-frame` and `:deleted-by`, the functions on the
  stack when it was deleted (the fixture notes the last 8 deletions on `delete-frame-functions`), instead of sampling
  a dead frame until its deadline. The session's output lists every test
  that skipped by name (`  SKIP NAME`), so a green tier shows what it did not run.
- **A frame resized.** The GUI sessions' root frame is fullscreen, and a fullscreen frame keeps its output's size: a
  `set-frame-size` there does nothing, and a row that checked the windows after it passed on the size it had. A row
  that resizes leaves fullscreen first with `(drgnx-test-frame-fullscreen FRAME nil)` (on Nidhogg's shell it first
  waits for the compositor's answer, `nhwl--frame-states` without `fullscreen`, since a resize asked before that is
  dropped and a loaded machine can paint the old size twice first; then it waits until the size holds
  over presented frames, not for it to change: a frame with no bars leaves fullscreen maximized at the size it had,
  and returns the state to put back), then resizes with `(drgnx-test-frame-text-size FRAME WIDTH HEIGHT)`,
  which fails the test unless the text size took (within a character) and still holds over presented frames (a late
  configure would size the frame again under the row); its failure names the size the frame has, its fullscreen state
  and its windows' least height, under which a compositor may drop the request entirely. Going back to fullscreen
  waits for the size the frame had there when the helper left it. `test/ui/frame-size-helpers-gui-test.el` checks
  both against a late answer.
- **A window for what must not happen.** A test that asserts something does *not* happen (a second answer, a tick
  that starts nothing) lets processes and timers run with `(drgnx-test-pause SECS)` and then asserts. It is the only
  fixed real-time window in a test, and it can only miss a bug on a loaded machine, never fail a correct one. Not
  `sleep-for`: that runs one link of a timer chain. A helper converted to `drgnx-test-wait` never takes
  `(lambda () nil)` or `#'ignore` for a pause, since that now fails at the deadline. It says what may not happen,
  `(drgnx-test-pause SECS "WHY")`, in every tier, checked by `drgnx-lint/cond-tests-have-no-fixed-pause`: a pause
  with no reason is a settle, and a settle waits for its condition.
- **Inside the clock fixture** (`drgnx-test-with-clock`) it works unchanged: the deadline is read through
  `drgnx-test-real-time`. On a manual clock it polls with Emacs's own `accept-process-output` (`drgnx-test--accept`)
  and moves virtual time by the real time each poll took, so virtual time keeps step with these real-time waits; so
  does `drgnx-test-pause`. The fixture's advised wait moves virtual time by its whole timeout at once, so a real-time
  loop of it would race virtual time ahead (and run timers due minutes later inside a 0.2 s window).
- **A GUI test that makes a frame waits for it to be mapped**: `(drgnx-test-wait (lambda () (eq (frame-visible-p F)
  t)) :what "…")` before it redisplays. The compositor maps a new frame when it gets to it (pgtk under mutter:
  after `make-frame` has returned), and redisplay skips a frame that is not mapped, so its mode lines are never
  drawn (`drgnx-statusbar-ui/each-frame-has-its-own-full-bar`).

Load it as the other fixtures are loaded: `(load (expand-file-name "test/fixtures/wait-fixture" drgnx-dir) nil t)`.

### Test ports

A test never picks a port by chance. The mock LLM (`test/fixtures/mock-llm.el`) is started with
`(drgnx-ai-test-mock-llm nil SCRIPT [LOG])`: it listens on a port the system picks and reports it on one line
(`MOCK-LLM-PORT N`), which the call reads before it returns; the process's `:port` property is that port, and the
config is written with it. The readiness check is that report, so another program listening on a port cannot pass for
the mock. A number instead of `nil` asks for that port and errors when it is taken. A "dead provider" that must refuse
connections uses `(drgnx-test-free-port)`: a port a listener of this Emacs just bound and released. The mock CDP and
MCP servers listen on `:service t` and return their port the same way.

### Measuring in a unit test (`test/fixtures/measure-fixture.el`)

A test that guards a cost asserts what load does not move. Load the fixture as the others are loaded:
`(load (expand-file-name "test/fixtures/measure-fixture" drgnx-dir) nil t)`.

- **Allocation first.** `(drgnx-test-alloc BODY…)` is what BODY allocates: one unmeasured run, then the least of three
  measured runs of the `memory-use-counts` delta summed over its seven kinds (conses, floats, vector cells, symbols,
  string characters, intervals, strings), less the 7 conses the reading itself makes, so an empty BODY gives 0. The
  same code on the same Emacs gives the same number however loaded the machine is. A bound is
  `ceil(1.25 × measured on 31.1)`, the number in the commit message; "stays linear" or "does
  not scan the whole file" is a ratio between two sizes (A-45: the sticky segment at line 9000 allocates at most
  1.25 × the one at line 1000; a walk over the lines between allocates 45231 against 5231).
- **Compile what you measure.** Tests load code from source when it is newer than its `.elc`, and interpreted code
  conses for its own bookkeeping. `(drgnx-test-compile PREFIX…)` byte-compiles in place every interpreted function
  whose name starts with one of the prefix strings, so the number is what users run and does not depend on which
  test compiled what before. BODY itself runs as written: its own `let`s count when the test file is loaded from source.
  A bound read from `memory-use-counts` directly (a fixed number of conses, "conses nothing") compiles first too: in
  a checkout without `.elc` files it fails on every run otherwise. A ratio between two sizes of the same call does not
  need it (the interpreter's share is the same on both sides).
- **CPU when allocation cannot say it.** `(drgnx-test-cpu-ms (&key (n 50)) BODY…)` is the median `current-cpu-time` of
  N runs, in ms (with N even, the mean of the middle two). CPU time moves less with load than wall clock, but it
  moves: keep 3× headroom over the host's median.
- **Wall clock only with `:timing`.** A test that must time itself on the wall clock is tagged `:timing`; `check`
  runs those alone. A budget on a wait (an onboarding step's seconds) runs on the clock fixture instead and reads
  `drgnx-test-clock-now`: the step's timed waits move virtual time by the real time they wait, and a provider's delay is
  a virtual timer, so a loaded machine cannot fail it (FLAKY-2, `drgnx-ai-onboard/the-role-tests-run-side-by-side`).

### Scripted processes (`test/fixtures/scripted-process.el`)

A race between a child's output, its exit and Emacs's reads (class C) shows up only under load, so a test forces the
ordering instead of hoping for it. `(drgnx-test-scripted-process NAME &key buffer filter sentinel)` starts a `sh` child
that does only what the test tells it, through a FIFO in a fresh directory under `temporary-file-directory` (never
`~`; the child removes it when it exits). Its stdin is the process's own, so `process-send-string` and
`process-send-eof` reach it as they would a real child.

- `(drgnx-test-proc-emit P TEXT)`: the child writes TEXT to its stdout, after everything it was told before. The call
  returns at once.
- `(drgnx-test-proc-exit P CODE &key before-read)`: the child exits with CODE. With `:before-read t` the call returns
  only once Emacs has recorded the exit, and it has read none of P's output and run no filter, sentinel or timer (it
  blocks in `call-process`). Output and exit are then all pending when Emacs next reads, and `process-live-p` is
  already nil while the sentinel has not run (M3b-19).
- Telling an exited child anything more is an error.
- `(drgnx-test-proc-await-exit P)`: the same wait for any process P.
- `(drgnx-test-with-exit-before-read BODY…)`: every `make-process` in BODY returns its (real) process only once the
  child has exited and Emacs has recorded the exit — a child that ends at once, before the code that started it sends
  it anything or reads it. For children that need no input (`git status`, a `git blame` git refuses).

What Emacs guarantees, and what the tests (`drgnx-test-proc/`, each ordering 100 times out of 100) force:

- **Output, then exit, before Emacs reads:** the filter gets all the output, and the sentinel runs after it.
- **No filter call after the sentinel:** before it runs a sentinel, Emacs reads the output left and closes the pipe.
  The sentinel can still run *inside* a filter call: a filter that waits (a nested `accept-process-output`, `sit-for`,
  a synchronous request) lets the last output and the sentinel run before the call goes on. Code after a wait in a
  filter must expect the process to be finished.
- **`process-send-eof` after the exit** signals `Process NAME not running: finished` (A-44), before the sentinel and
  after it: a runner that sends EOF to a child that may already have exited handles that error
  (`(ignore-errors (process-send-eof p))`), and still reads the output the child left.
- **Sentinels of two processes may run in either order** (Emacs ran the newer one's first): code that starts the same
  check again keeps the latest process and ignores an older one's late answer, and a request while a check runs is
  coalesced into one more check after it, never dropped (Review's HEAD check, `drgnx-review--check-head`).
- **A fast child may be gone one line after `make-process`**: a test that asserts something while the child runs
  (a timer it owns, a live process) uses a child that waits until the test lets it go (a file it polls for), never
  `true`.

Concurrency tests use explicit barriers (A-23) — a scripted step, a done flag, a marker the child writes — and never
sleeps: a sleep only makes the race rarer.
