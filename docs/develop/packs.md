# Language packs

A language pack is the language part of an extension: a folder with `extension.toml` and one manifest, `pack.toml`,
plus tree-sitter queries and test fixtures (see "The extension file" below). It is data
that names programs: it contains no code, but it can name a language server, a formatter or a debug adapter that
drgnx starts for you. The format and its rules live in the `skald` crate (`crates/hub/skald`); this page is the
contributor reference. (The user pages arrive with the Extensions side of packs.)

## Layout

```
extension.toml           what all parts share: schema, id, name, version, license, maintainers, [parts]
pack.toml                the manifest of the language part (TOML data: nothing is evaluated)
queries/tags.scm         definitions, references, docs
queries/chunks.scm       containers, wrappers, splits, cut points
queries/inline.scm       optional "not a value" patterns for inline values
queries/folds.scm        optional fold ranges (below; without it, the definitions of tags.scm fold)
queries/highlights.scm   the generic mode's highlighting (below)
test/…                   fixtures and goldens
README.md, LICENSE       shown as inert text
```

## The extension file

`extension.toml` holds what all parts of an extension share, and `[parts]` names the file of each part
(`language = "pack.toml"`). A key stands in `extension.toml` or in a part's file, never in both. A folder with only
`pack.toml` is still read.

### An agent program of an extension

`[parts] agent = "agent.toml"` names a program that speaks ACP. An extension may have this part alone. Such a program
can only chat: drgnx holds no lock for it, so it is no worker, no manager and takes no job. The file has a closed list
of keys, and each other key refuses the agent part by name (the other parts of the extension stay usable):

```toml
schema = 1
[program]
find = "gem-agent"          # one file name on the PATH of the login shell
args = ["acp"]              # the words that let it act without a question are removed
install = "..."             # shown as text; drgnx never runs it
[start]
acp = 2                     # 1 or 2
env = { NO_COLOR = "1" }    # LANG, TERM, NO_COLOR, or a name that starts with the id (GEM_)
[reach]
hosts = ["api.gem.example.com:443"]   # names with port 443; no address of numbers and no private name
```

The card shows the program, its arguments, its variables, its hosts and the install text, and says what the program
sees. A new one of these lines asks again at an update. The profile of the agent has the extension's id as its name. It
is made from the installed record at each read and is no setting. Its session reads the project as a chat does, reaches
the hosts of the card and no other, and has as its `HOME` the folder `<data>/agent-homes/ID/`, never the user's.
Remove deletes that folder, and the page of the extension says so.

## A new built-in language

A folder `packs/NAME/` and one line in `crates/hub/skald/src/builtin.rs` (`FOLDERS`). The index, the highlighting,
folding, definitions, the language server and the debug adapters read it from the folder. What the index needs:
`[files] extensions` and `shebangs`, `[hrafn] lang` and `chunks`, the grammar pin, and `queries/chunks.scm`,
`tags.scm`, `folds.scm` and `highlights.scm`.

## The manifest

One TOML file. Every key is known; a misspelt or unknown key is refused with its path and its line
(`grammars[0].tree_sha265: line 17: unknown field`). A manifest of another `schema` is refused at the path `schema`.

| Key | Meaning |
|---|---|
| `schema`, `summary` | `schema` is the manifest format (1). With no `extension.toml`, also `pack`, `version`, `name`, `license`, `maintainers` |
| `[files]` | `extensions` (no dot), `names`, `shebangs` (regexps on the interpreter's base name), `mode_regexp` |
| `[files] leaves` | folder names under which another pack that claims one of the extensions has the file; everywhere else this pack has it. Two packs can claim an extension only when exactly one of them has this key. The index reads the extension alone, so it does not follow the folders |
| `[[grammars]]` | units keyed by language `name`. Pinned: `repo` (https), `commit` (40 hex), `tree_sha256` (64 hex), `src`; or referenced: `from_pack`. `required = true` must load before the mode is remapped |
| `[mode]` | `generic = true` (with `indent = [["NODE", N], …]`), or `ts = "MODE"` with `builtin = true` (and `classic = "MODE"`), or `ts = "MODE"` with `package = "PKG"` |
| `[[servers]]` | a language server: see "Language servers" below |
| `[format]` | `formatter`, `command`, `standard`, `config_files` |
| `[hrafn]` | `lang`, `tags`, `chunks`, `docs = { line, block, members, top }`, `sigil` (the character a structural pattern's `$` becomes), `helpers` (a closed set: `js-callback-body`, `c-declarator-name`, `lisp-forms`), `extensions` (when the index reads fewer than `[files]`), `tests` (file name endings of tests) |
| `[origin]` | `decls`, ast-grep templates |
| `[[adapters]]` | debug adapters (docs/develop/debugging.md, "Adapters") |
| `[inline]` | `functions`, `loops`, `names`, `query` |
| `[requires]` | `packs`, `packages` |

## Language servers

One `[[servers]]` table for each server. The core names no server: what it must know is here.

| Key | Meaning |
|---|---|
| `id` | the server's name; `servers.<id>.*` are the user's settings for it |
| `languages` | the packs whose files the server answers for |
| `command`, `find`, `install` | the program, as for an adapter |
| `read` | the folders of the home folder that the server reads (`~/...`), as a build cache or a registry; the sandbox shows them read-only |
| `ready` | `{ rule = "initialized" }`, `{ rule = "progress" }`, or `{ rule = "notification", method, field, values, failed_field, failed_values }` |
| `initialize` | `capabilities` (over the service's own) and `options_from`, the key of `settings` sent as `initializationOptions` |
| `settings` | the server's settings while no code of the project runs; `{folder}` in a string is the server's own folder |
| `settings_with_project_code` | the settings that go over them when the user allows the project's code |
| `project_code` | what the server can run of the project, in words. A fetched pack's word is shown as not checked |
| `needs_project_code` | the server cannot work without that: it starts only where the user allows it |
| `memory` | the memory that the server is expected to need, in MiB |
| `reload` | `{ method, files }`: the request that makes the server read the project again |

There is no key for the network: a server never has one.

This version installs no server. `command` and `find` do not start one: the user names the program in `servers.each`.

## Names

A fetched pack may not use a built-in pack's name, a language name the index already stores (`shell`, not `bash`;
`typescript`, `tsx`, `jsx`), or a grammar language name a built-in pack owns (it references that grammar with
`from_pack`). `skald::reserved` holds the tables. A built-in pack's `hrafn.lang` must be one of the stored names.

## Rules for a pack that is not built in

`drgnx packs check` and the pack job refuse a fetched pack when:

- a command's `argv[0]` is not the program its `find` or `install` names (a bare name, a `{tools}/…` path, or
  `{program}`); a formatter's `argv[0]` is a bare program name;
- `argv[0]` is a shell or an interpreter (`sh`, `bash`, `python*`, `node`, `ruby`, `perl`, `env`, …) and the arguments
  carry inline code (`-c`, `-e`, `--eval`, …);
- it claims a file extension, a file name, an interpreter pattern, a classic mode or a debug launch type that a
  built-in pack, the adapter table or another installed pack owns, or pins a grammar another pack already pins;
- an `install` recipe has no digest (`sha256`, a pip `hash`); `system` is shown and never run.

## highlights.scm

A pack may use only these predicates: `#eq?`, `#match?` and `#not-match?` with a portable
regexp (literals, `.`, classes, `^ $ * + ? |`, groups), `#any-of?` and `#not-eq?`. `#set!`, `#lua-match?` and other
predicates, `{n}` intervals, `\d`-style escapes and `(?…)` groups are refused.

Markdown has a second grammar and a second query, `queries/highlights-inline.scm` (`queries/inline.scm` is another
thing: the inline-values query). The block grammar `markdown` parses the whole text; then `markdown-inline` parses each
`inline` and `pipe_table_cell` node by itself, its named children cut out of the ranges, so a mark left open in one
paragraph does not reach the next. Its spans paint over the block spans. A text above 4 MiB has the block colours only,
and so does one with no `markdown-inline` library. The editor's table of second grammars is `skuggsja::highlight::inline_of`.

The row of a second grammar may say `part_bytes_most`: the longest inline part, in bytes, that it reads. A longer
part stays plain, and the colours of the first grammar stay. The editor reads it, and `packs check` gives that grammar
no longer text in its parser test. No other grammar row may say it. `markdown-inline` says 16384: marks that stay
open cost it more than linear time and deeper recursion with each byte (200,000 bytes of them overflow a stack of
2 MiB; with the parser's runtime not optimized, the worst marks take 196 ms for 8 KiB). A parse that nobody
waits for (a newer version, a text read again, a closed document) is cancelled through the parser's progress callback.

The query of the colours runs on the UI thread, so it is bounded for every language, by work and not by a clock. A step
of the runtime's query cursor looks at the siblings after a child up to one with a name; a broken text gives a node with
a very long run of children with no name, and the query then takes the square of that run. The parse job notes such
parts (`heavy`, a run above `RUN_MOST`), and no query is asked about them. A query past `QUERY_WORK_MOST` callbacks of
the cursor is stopped, and its rows stay without colours until the text changes.

A pack's installed library counts only at the pin this binary ships (`skald::state` says `Absent` for an older one, and
the registry does not open it), so a new pin is offered again in the editor.
## Checking a pack

```
drgnx packs check DIR [--builtin] [--other DIR]… [--sources DIR]
```

Reads `pack.toml`, every file it names,
`queries/highlights.scm` (required for a generic mode with a grammar; an error in a pack that pins no grammar), and refuses a symlink leaving the folder. `--builtin` runs only
the schema rules; `--other` adds the packs whose claims count. Exit 0 when it passes, 1 with a line per problem, 2 for
bad arguments.

**The parser test.** When the schema rules pass, each grammar that the pack pins is built by the pack job (below), in
the sandbox: fetched, or read from `--sources DIR` as `sync` reads it. The pack's query files are compiled against its
first grammar (`highlights-inline.scm` against `NAME-inline`). Then each grammar parses the rows of
`skald::job::STRESS_ROWS`: a broken text, its cuts, and 200 KB of each mark that is opened and never closed. Each row
has a child of its own with the load check's deadline, so a grammar that crashes or loops fails the check with its row;
a parse that only takes long is cancelled, as the editor cancels it. Some grammars give the progress callback no
chance, or need time that grows fast with the text: when the deadline ends a row of 200 KB, the same marks in 25 KB run
in a new child and must end by themselves, in at most 10,000 calls of the callback. A crash, a failed allocation or an
end that is not the deadline's is a failure at either size. A grammar that cannot be fetched or built is a
failure, never a skipped test. Nothing is installed. The same check holds for the built-in folders and for an
extension of another person.

## The pack job's grammar half

`skald::job` builds what a manifest pins (`packs sync --builtin` and `packs install` drive it):

1. **Fetch** each grammar at its `commit`: `git fetch --depth 1 REPO COMMIT`, else a full fetch, then a detached
   checkout and a check that `HEAD` is the commit. `REPO` is a public `https` address with no user name or password.
   git runs in its own child of this binary (`packs fetch`, `muninn::parse_worker::fetch_launch`), in the sandbox
   (full tier only; where it refuses, nothing is fetched):
   - no user or system config, no template, no prompt, no hook, no submodule, no credential helper, `https` alone,
     and a redirect fails the fetch ("the address moved"). It always checks the server's certificate;
   - it writes one private folder, and its network is one socket, to a proxy of this one fetch that reaches the
     repository's host and port alone. A host on a private address is refused. The user's `https_proxy` and
     `no_proxy`, read by the command that starts the fetch, chain that proxy (see [gleipnir.md](gleipnir.md)); the
     proxy's user name and password never reach the sandbox. A fetch that the proxy stopped says why.
     `SSL_CERT_FILE` and `SSL_CERT_DIR` are shown to it;
   - at most 1 GiB comes over the network. Before the checkout, the tree is measured from git's objects: at most
     2 GiB in 100000 files. No one file may pass 2 GiB (Linux). `.git` is removed before the tree is used.
2. **Tree hash.** `tree_sha256` is the sha256 over the sorted lines `MODE PATH sha256(blob)` (one per file, `MODE`
   `100644` or `100755`, a top-level `.git` left out) of the tree. A symlink or any non-regular file is refused. It
   depends on neither git's SHA-1 nor `git archive`. A name that is not UTF-8 or holds a newline or a `\`, and two
   names that differ only in case, are refused.
3. **Build** `parser.c` (plus `scanner.c` or `scanner.cc`) from the grammar's `src` folder into
   `libtree-sitter-LANG.so` (`.dylib` on macOS) with the `cc` crate, with target and host set explicitly because
   there is no Cargo build-script environment at runtime. The compiler runs in its own child of this binary
   (`packs build`, `muninn::parse_worker::build_launch`), in the sandbox: a source may include any file that it names.
   It reads a copy of the whole source tree, writes one private folder, has no network, has 8 GiB of address space and
   512 open files and at most 512 MiB in any one file on Linux, and its process group ends after 10 minutes. The parent
   takes the library only when it is a regular file of at most 512 MiB, on each system. What the compiler says is shown
   with no control characters. It needs a C compiler in `/usr/bin` or `/bin`. A source folder (`--sources`) is copied first,
   then hashed and built from the copy. Where the sandbox refuses, nothing is compiled.
4. **Load check.** The library is opened, `tree_sitter_LANG` is found, and its ABI must be at least the floor
   (`Options::min_abi`: 14 in `packs sync --builtin` and `packs install`, the registry's own floor
   `skald::registry::MIN_ABI`). The library's sha256 is recorded as the lock's `lib_sha256`, a local
   integrity check that the registry repeats when the hub or the editor loads the library; it is not reproducible across
   compilers.
5. **Queries.** Every query file of the pack is compiled against its grammar, so a node the grammar lacks fails the
   job, not a buffer.
6. **Stage.** Work happens in a folder of the staging folder that is always removed. Only when every unit passed are
   the libraries moved to `grammars/LANG/COMMIT/`, so any failure leaves staging as it was. Folders are
   content-addressed and never rewritten.

The test fixture is the vendored tree-sitter-json grammar (MIT) in a throwaway git repository.

## `drgnx packs sync`, `load-check` and `pin`

```
drgnx packs sync --builtin OUT [--packs DIR] [--sources DIR] [PACK…]
drgnx packs load-check LIB NAME MIN_ABI [FILE=PATH]…
drgnx packs build NAME TREE SRC OUT
drgnx packs fetch REPO COMMIT DEST
drgnx packs pin REPO COMMIT [--src DIR]
```

- `sync --builtin` is the job above for the built-in packs PACK (the hub's twelve when none is named): the libraries go
  to `OUT/grammars/NAME/COMMIT/` and their lock to `OUT/drgnx.lock.toml`. With `--sources DIR` each grammar's checkout
  is read from `DIR/NAME/COMMIT/` and not fetched. With `--packs DIR` the language folders are read from DIR (a source
  tree's `packs/`) and not from the installed ones: the program has no language compiled in, so a build from a tree
  names it. The tests of every crate that parses code use this (`test/packs/hub-grammars.sh`).
- **Loading a grammar runs its code, so it never happens in the process that matters.** `sync` runs the load check, the
  ABI check and the query compile for each library in a child of the same binary (`load-check`, one answer line, a
  60 s deadline). A grammar that crashes or loops there fails the job with the signal or the deadline in the answer;
  the hub, which runs `sync` as a separate process, is never involved. The child runs in the same Gleipnir sandbox as
  the parse worker (`muninn::parse_worker::check_launch`, one policy for a fetched library: full tier only, reads only
  the library and the query files, runs this binary as the sandbox's helper, no write, no network, 1 GiB of address space, no core dump). Where the
  worker refuses (the reduced tier, no backend), `sync` fails with the same reason. The data folder is closed to every
  sandbox, and both the job's work folder of an install and the installed libraries are in it, so the child reads copies
  in `<tmp>/drgnx-grammar-UID/`, which are removed when it ends (a temporary folder mounted `noexec` cannot serve: the
  load fails there). The library is never loaded in the
  caller's own process. `skald::job::Options` requires the three launchers (`check_launch`, `build_launch`,
  `fetch_launch`); only skald's tests give plain ones (`plain_launch_for_tests`, `plain_build_for_tests`,
  `plain_fetch_for_tests`, feature `test-support`, which also lets git read a local folder). `build` is the
  compiler's child and `fetch` is git's; `sync`, `install` and `pin` start them, a user does not.
- `pin` fetches a grammar at a commit and prints the `repo`, `commit`, `tree_sha256` and `src` lines of its
  `[[grammars]]` entry, and the ABI its `parser.c` declares (a comment line). A commit with no `src/parser.c` is
  refused (Swift's and SQL's `main` have none).

## Installed packs: the lock and the records

The built-in packs are the folders of `packs/`. What is installed is in the lock, `<config>/drgnx.lock.toml`. Its one
owner is `skald::lock`: `packs install` is its one writer (`skald::lock::write`, atomic), and the hub, the doctor and the
Extensions view read it through `skald::lock::read`, which refuses a lock of another `schema` or with a key it does not
have.

```toml
schema = 1
removed_packs = ["go"]          # packs you removed: a plain `packs install` skips them

[[packs]]                       # the language packs you installed
name = "python"
wanted = true

[[grammars]]                    # the built grammars: <data>/grammars/NAME/COMMIT/libtree-sitter-NAME.so
name = "rust"
commit = "18b0515f…"
lib_sha256 = "…"
```

**Which libraries the hub and the editor open.** To load a grammar library is to run its code. So the registry opens a
row of the lock only when its `name` and `commit` are a pin that this binary ships (`skald::builtin::ships`). Each other
row is `Missing::NotShipped`, and the files read as text. A row of the lock is made only from a
`skald::builtin::ShippedUnit`. Only two sandboxed children open any other library: the load check and the parse worker.

An installed pack of another person has one record, `<data>/packs/NAME/source.toml` (`skald::installed`). Its files and
libraries are in the version folder beside it, `<data>/packs/NAME/TREE/`, named by the pack's tree hash and never changed
once the record names it. The record is written last, with an atomic rename, so it never names a version that is not all
there. It holds where the pack came from (`folder` with its `path`, or `git` with its `address` and `commit`), the name of
its `highlights.scm` when it has one, and each grammar's `name`, `commit`, `tree_sha256`, `lib_sha256` and `abi`. A record
of another schema or with a key it does not have leaves the pack out, and the log says why. Such a pack writes no row
into the lock and nothing into `<data>/grammars/`. The command that writes records (`packs add`) is not built yet, so no
pack of another person is installed. The lock's `[[packs]]` rows wait for it too.

**The states of a pack** are `skald::state::State` and change only through `skald::state::transition`: `Absent`, `Asked`
(the source is here and the user is asked about its tree), `Working` (fetch, build or release), `Installed`, `Failed` and
`Removed`. A yes names the tree that was shown, and each operation has a number, so a late answer of an old operation
changes nothing. An installed version stays while another is fetched, asked about or built, and after a failure or a
stop. A restart ends `Asked` and `Working` as `Failed` (interrupted).

## The hub: one owner of the states

`holl::packs` owns them. What a pack is at rest is read from the disk at each question: the lock for a shipped pack
(`skald::operate::shipped_state`), the record for a pack of another person. In memory is only what is under way, what waits
for the yes and what failed; each change goes through `transition` and is one change of the bus store `packs`. A stop of
the hub therefore loses a failure, and keeps `Failed (interrupted)` for an operation by the staged source that it leaves
in `<data>/packs/.staging/`. At its start the hub removes that folder, and from each pack's folder every version that the
record does not name, unless a process has a file of it mapped (`skald::operate::clear`). A pack whose record does not
read keeps everything.

The methods are `packs/list`, `packs/add`, `packs/install`, `packs/remove` and `packs/missing`, all for the user's
connection alone. `add`, `install` and `remove` answer when their work ends. The work is a task of its own, so a caller
that goes away does not stop it. One fetch or build runs at a time. After a change the search reads the packs again
(`search/packs-reload`). `packs/missing {project}` names the shipped packs that the project's files need and that are not
installed. The files are the names that the search has of the folder (`hrafn::rank::names`): with git, the tracked and
the not ignored ones; without git, the ones on the disk.

A shipped pack with no grammar is installed from the start. A removal of a shipped pack puts its name in the lock's
`removed_packs` and drops the rows of its grammars, except of a grammar that another installed pack has too; the libraries
stay on the disk.

## The signed list

An extension is a folder with `extension.toml` and its parts. Each extension has its own repository. One list
repository, `drgnx-extensions`, holds `list.toml`, `list.toml.sig` and its words (`README.md`, `AUTHORS.md`); the editor reads only the two. The list says what may run in the editor:

```toml
schema = 1
number = 12
date = "2026-12-31"

[[extension]]
id = "rust"                  # the short name, as in extension.toml
name = "Rust"
version = "1"
address = "https://github.com/black-dragon-foundation/drgnx-ext-rust"
commit = "0123..."
# folder = "sub/folder"      # if the extension is not at the root
hash = "4567..."             # over all files of the folder: the yes is for it
size = 24000
endings = ["rs"]
# what it gives, for its row in the view: kinds of parts (colours, definitions, server, formatter, debugger)
kinds = ["colours", "definitions", "server"]
# uses = ["html"]            # extensions that it takes grammars from: offered with it, ticked, each can be left out

[[extension.ready.linux-x64]]
grammar = "rust"
commit = "89ab..."           # a commit with one file, on a ref of the repository
sha256 = "cdef..."
```

**Making it.** `etc/extensions-repos.sh OUT` makes one local repository for each folder of `packs/` and the list
repository; nothing is pushed. `--previous DIR` goes on from the last publication. The ready parsers come from the stage
`ready-parsers` (`etc/extensions-ready.sh`): it builds each grammar two times from the pinned source with no network (the pack job
maps the build folder out of the library, so the bytes do not depend on it) and
keeps only equal bytes; `--ready linux-x64=DIR` puts each into its repository as a commit with one file on a ref
`ready/...` and writes the rows. The parser is held by a light tag, so a repository has one branch, `main`; the
author of each commit is `user.name` and `user.email` of the git settings of the tree that the script is in. Rows of a platform that a run does not name stay while the grammars are the same, and
the run stops when they are not. Only `linux-x64` has ready parsers now; on another platform an extension with a grammar
fails with "The list has no ready parser for this computer yet.", unless its parser is on the computer already.

**Signing.** The list to sign is `etc/extensions-list/list.toml`. The user runs `bash etc/extensions-sign.sh KEY` in a
terminal (`ssh-keygen` asks for the key's password). The two public keys are `etc/extensions-list/keys.pub` and
`RELEASE_KEYS` of `skald/src/signature.rs`; a test holds them equal. A release takes the signed list from that folder
into `share/extensions/`, and the same two files are the list repository that **Refresh** reads. A list whose signature
is not of the two keys, or whose hashes are not those of `packs/`, fails the tests and the editor's `--self-check`,
and so does a text of the download with no row. A release with no list says "no signed list in this build" in the log
of its bundle.

The name of a repository says nothing about other people's extensions: drgnx reads no id and no trust from it. Our
repositories are `drgnx-ext-NAME`; other people name theirs as they want.

A row of ours counts as ours, so each `[[extension]]` row names our repository of its id and no other, its ready
libraries too. The script signs no list with another row, and names the row; drgnx takes no such list (the hub's read
and the check of the list of the tree). Only the plain form of a line is read by the script.

**The signature** is `ssh-keygen -Y sign -n drgnx-extensions` with an Ed25519 key (`skald/src/signature.rs`). drgnx
has two public keys, the first and the spare. It keeps the highest number that it took and whether the first key
ended. A list with a lower number is refused, and also one whose number is more than 1,000 higher. The first good list
of the spare wins over each list of the first key and ends that key (`skald/src/list.rs`). A build has no way to add
a key.

**The newer list** that Refresh took is kept in `<data>/extensions/.list` (`skald::store::TAKEN`, a folder that
`store::clear` leaves). When it is gone and the record holds a higher number than the list of the download, the old
list stays refused: `extensions/shelf` says `gone`, and the page asks to get the list again.

**What is installed** is in `<config>/extensions.lock.toml` and `<data>/extensions/ID/HASH/`
(`skald/src/store.rs`). The hub is the only writer (`holl/src/shelf.rs`). The files are copied, the hash of the copy
must be the hash of the list, and only then the folder is put in place. A ready parser is read one time; the bytes
with the hash of the list are the bytes that are written.

**What is on the computer comes first.** When the download's text of an extension has the hash of its row, the files
are taken from the download; a parser on the disk is taken when its hash is the list's, or is the one that the older
install's `drgnx.lock.toml` names. So a removed language comes back with no network (`skald::store::Kept`).

**Install from a folder** takes a folder with the list (`drgnx-extensions/`, or the two files), one checkout for each
repository under the last part of its address, and each ready parser as `ready/SHA256`. The signature check is the
same.

The methods are `extensions/*` (`runstav/src/methods/shelf.rs`). Install, update and remove are never for a program
of an agent. Nothing is fetched before the yes.

| Method | Answer |
|---|---|
| `extensions/shelf` | the list's number and date, and one row for each extension with its state |
| `extensions/refresh` | fetches the list and takes it |
| `extensions/missing` | the languages of a project that no installed extension has |
| `extensions/install`, `update`, `remove` | at most four installs run at the same time; one that fails stops no other |
| `extensions/stop` | ends what runs |

The changes of the rows are events of the bus store `packs`. No program installs a language server yet:
`extensions/missing` names none, and `install` refuses them.

### Announced extensions

The list can also name extensions of other people. Such a row is only an announcement: drgnx did not check the
extension.

```toml
[[other]]
id = "my-language"           # a-z, 0-9, - and _, at most 64
name = "My Language"         # printable ASCII, at most 80
summary = "One line."        # at most 300 characters; no line break, hidden or direction character
address = "https://example.org/me/my-language"   # https, at most 300, ASCII with no space
# kinds = ["colours"]        # colours, definitions, server, formatter, debugger
```

These rows are `List::others` (`skald/src/others.rs`), never `List::rows`, so nothing that asks whether something is
in our list reads them: not the hashes, the ready parsers, `runs_here`, the owner of an id or a file ending, the
updates, the withdrawn versions or the question about missing languages. A row is left out, with a warning in the
log, when a text is over its limit, the address is not such an address or is one of ours, its id or address stands a
second time, or its id or name is or reads like one of ours: the ids and names of our rows and the built-in names,
compared without case, spaces, `-`, `_` and `.`, with `0` as `o`, `1` and `i` as `l`, `5` as `s`, `rn` as `m` and
`vv` as `w`; a name with `drgnx` in it too. A bad row never stops the list. At most 1000 are read.

`extensions/shelf` gives them as `other`, without those that are installed (same id or same address). The view adds
one as **Add by address** does: `extensions/inspect` of its address after the press, then `extensions/add`.

`etc/extensions-repos.sh` keeps these rows after ours and stops when one reads like ours; a change of them makes a
new list. `etc/extensions-sign.sh` shows them before it asks for the password, and signs no list with a table in a
form that it does not know.

### What the card says

Before a yes the hub gives a card (`skald/src/card.rs`): the parts, and one line for each thing that the extension
makes drgnx run, read or get (a command line, the settings of a server, a folder, the host of a download, the
repository of a parser, a helper of a debugger, a file ending). An expression that a debugger has the user's program
evaluate (`thread`, `value`) has a line of its own, "Runs in your program while you debug": the yes to the card is
its permission, for an extension by address too. The helper files are drgnx's own: only an extension of ours names
one. An update asks for more when it has a line that the installed version has not; the kind, the name and the value
are compared.

| Method | What it does |
|---|---|
| `extensions/inspect` | the card of an id, or of an address at one commit; it fetches, and installs and runs nothing |
| `extensions/add` | the yes for an address: the hash of its card |
| `extensions/update` | the newer version. When it reaches more, or is not ours, it needs the hash of its card. The hub compares, also when the view did not ask |
| `extensions/page` | the row, the card of the installed version and the versions, from the disk |
| `extensions/back` | the version before, which stays on the disk; a version that a list withdrew is refused |

All but `page` are never for a program of an agent. `extensions/install` refuses a newer version of an installed
extension. An extension that is not in our list comes by its address: only `https` with plain ASCII, the host alone
is reached and no private address, no redirect is followed, and its files are at most 16 MiB. The card shows the
address that was used. It is refused when its id is one of our list, or when a text of it is too long or holds a
control character or one that turns the direction of the text. A file ending of our list stays ours unless the user
gives it on the card. Its parser never runs in the editor or the hub.

The setting `packs.off` names the extensions that are turned off; in a project's own file it counts for that
project. While an extension is at work, its row has `got`, the bytes on the disk, and the store changes at each step
of 1 % of its size.

### Where the languages come from

A release has no language in its binary. Each program reads them at its start (`skald::builtin::open`); the hub reads
them again after the comparison below. Until the list of extensions is public they come with the download, in
`share/extensions/adopt/` (`xtask/runner-bundle.sh`). `skald::builtin::download_texts` is the one place that names
this folder. Without a record the program reads that folder; with a record it reads the folders that the record names,
so a removed language stays away and a changed text is read as the user left it. Which parser commits may run outside
a sandbox comes from the texts of the download. One other way in: a parser that an install put in place has the
signed list beside its library (`skald::registry::keep_list`), and it also loads when that list has a good signature
and names the bytes for this computer, so a later list can bring a new pin. A test build (feature `test-grammars`) has `packs/` compiled in
and reads no folder.

In the hub, the parser set holds one snapshot of the languages: their texts, names, queries, servers and debuggers from
one read, with the parsers that load then (`hrafn::chunk::Kinds`, `ParserSet::build_of`). A change makes a new set
(`search/packs-reload`), and each reader takes the set that it parses with, so no reader sees a part of the old and a
part of the new. So a language that a later list brings, or that the user adds, is there with no restart: the index,
search, the outline, the language servers and the debug adapters read it from the set. A test build keeps its compiled
set.

The parser of an extension that is not on the signed list is not built and never runs: the language has its name, its
servers and its debuggers, and its row says why it has no colours and no definitions. The page of a language says so
when one of its queries does not compile against its parser (`ParserSet::query_fault`); the other languages work. A
language name (`[hrafn] lang`) has at most 31 bytes (`MAX_LANG_NAME`); a longer one is refused where the manifest is
read.

### The move of an existing install

At each start the hub compares the texts of the download and the lock of an older release with the record
(`skald/src/adopt.rs`):

- each language that the record does not have and that was not removed goes in, on a fresh install too;
- each parser that the lock names at the commit of its text, and whose library has the hash of the row, goes in;
- for a language of the lock whose parser pin moved, the parser of `share/extensions/parsers/NAME/COMMIT/` goes in
  when the download has one. `etc/parsers-c78` has the pins of the release before. The stage `install-bundle` fills
  the folder (`etc/extensions-carried.sh`): the parsers that the artifact `hub-grammars` built and loaded, each with
  the sha256 of its ready row in the signed list. The list needs a ready parser for the platform of the release, or
  the release build stops (only `linux-x64` has rows now); a hand build names the language and goes on;

A row of `extensions/shelf` says `parser_missing` for an installed extension with a grammar that has no parser on this
computer, `extensions/missing` offers it again, and `extensions/install` brings the parser.
- a language that the older release removed goes, and one that it added comes back (the record keeps a copy of the
  lock, to see what changed);
- a text that came with a download and that the user did not change (its folder has the hash that was taken then)
  takes the newer text of the release. Where its parser pin moved, the old text and parser stay until the lock has a
  library at the new commit. A text that the user changed stays. In both cases the row of the Extensions view says
  that a newer one comes with the download (`newer` of `extensions/shelf`).

The record is written last, in one step. Nothing is downloaded. The old lock and its libraries are not changed, so
the older release still works.

A parser that the lock names at another commit than the text does not come over: the language keeps its text and
its server if it has one, has no colours, and its parser is asked for as any missing parser. The release brings no text for an
older pin, because the one such parser (YAML) writes past the runtime's buffer.

## The editor

The editor reads the grammars itself, from the lock and the folder of libraries, on a thread of its own
(`App::load_grammars`). It follows the bus store `packs` (`app/src/packs.rs`): after each change or resync it reads them
again, and only the newest read counts. When the set of grammars changed (a name, or the hash of a library), the views
have the new set, and a text keeps its colours unless its own grammars changed (`Highlighter::same_grammars`).
`drgnx packs install` ends with `search/packs-reload`, and the hub then tells the store `packs` of each shipped pack
(`Packs::disk_moved`), so the colours come without a restart.

**The question of the strip.** `packs::strip_of` makes it from the hub's row of the pack of the file's language, the
setting `packs.do-not-ask` of the open project (read with `settings/get`, as the editor reads no project file) and the
size limit `view.highlight-above`. It shows only for a shipped pack that has a grammar and is absent or failed, and only
when the file asks nothing by itself. With no hub there is no row, so no question. The words are in
`app/chrome/strip.luau`. `pack.install` calls `packs/install`; `pack.refuse` writes the setting in the project's own file
(`project-local`), or, for a file outside the project, keeps the answer for the session. The bus does not tell a change
of a project's own file, so the editor reads the setting again after its own write. `pack.later` (the close sign, "Not
now") keeps the language in memory until the editor ends. The hub's reason of a failed install goes to the editor's log,
and the strip says what is missing (`packs::why_words`).

## What a grammar may cost, and what it may not end

A grammar is a native library. The rule, which no change of an extension breaks: **a grammar that is not built in never
loads in the process of the editor or of the hub.** It runs in the parse worker (`hrafn-parse`, below); the editor
gets one when extensions bring grammars.

A built-in grammar has these limits against a hostile or broken file:

- **Hub.** A tree with a run of more than 100 unnamed siblings, or more than 1000 levels, is read as text: the pack's
  chunk query takes cubic time on such a run. The parse and the walks of one file have 10 s. The log and
  `drgnx search status` name the file and the reason (`hrafn::chunk::bounds`), and the editor shows the first.
  The resolver and the check of a change run no query of a pack, so they take a tree of any depth.
- **Hub workers.** The index (chunks, folds, references, the inline scan) and the structural search run the built-in
  grammars in parse workers. One limit holds for all packs together (`Launch::at_once`): half the machine's cores, and
  no more than the share of `search.cpu-limit`. The index cuts that many files at once and keeps their order. The
  workers end when the index pass or the structural search ends, and with the hub; no timer ends them. A file that
  ends its worker is read as text and is not tried again until its text changes (the hub keeps this in memory until it
  ends). The other files go on.
- **Editor.** A parse has 5 s and 4 s more for each MiB (`skuggsja::highlight::parse_time`); past it the file shows
  no colour, the status bar says so, and the text changes as before. The queries of one frame have a bound of work;
  rows past it get their colours in the next frames.

**Open risk, accepted:** a fault in a built-in grammar's own code (a crash, an assert, a loop that never asks the
parser's callback) still ends the editor. It also ends the hub where a call of a user or an agent parses in the hub's
own process: code moves and renames, signature changes, imports, reach, the check of a change and origin. The limits
do not contain it.

## Migrating the build before packs

`drgnx update` ends with `drgnx packs migrate`: the grammars the old build left in `<data>/tree-sitter/` become the
built-in packs that own them (`:wanted default`), built at their pins in one job. The old folder stays on the load path
after the packs' folders until every language in it has a build of its own, and then goes. A failure (no compiler,
offline) never rolls the update back: the old grammars keep highlighting, and `drgnx packs migrate` tries again.

## The chunker's rules: `queries/chunks.scm`

Hrafn's chunker takes what a top-level form defines from the pack's `queries/chunks.scm` (compiled into the hub with the
manifest, `hrafn::chunk::registry`), under rules fixed in `hrafn::chunk::engine`, in place of a Rust walker per language
(Rust, C, C++, shell, Python, JavaScript, TypeScript, TSX, Go, Java, C# and Emacs Lisp; Org, Markdown and TOML keep their chunkers).
A pattern captures `@definition.KIND` (the node that defines; the kind is the suffix) with `@name`; `@container` on a node
whose `body` field holds members; `@transparent` on a node a definition may sit inside that is itself the member (a `const`
statement, a C `declaration`, a Go `var` declaration); `@skip` on a go-between (a Java enum's declarations, Go's `var (...)`
list); `@wrapper` with `@wrapped` for `export` and decorators; `@doc` with `@docowner` for a docstring.

1. A top-level form's definitions have no span of their own.
2. A definition counts when every node between it and the form is a wrapper, a transparent node, a skip node or a
   container's body, at most four containers deep: nested functions and closures are not symbols.
3. A member's span and doc anchor are the child of the container's body that holds it.
4. `(#set! drgnx.split)` gives each definition its own span, only when the form holds more than one such definition (Go).
5. Of the patterns that capture one node as a definition, the first in the file decides (a method pattern before a
   function pattern); `(#set! drgnx.name "c-declarator")` has the named helper find the name.
6. `docs = { line = "///", block = "/**", members = [...], top = [...] }`: members take a line comment run, a `/** */` block or
   a docstring; Rust's top-level items take line comments too; a form's own doc is its docstring, then its block, then
   its line comments.

The engine was checked against the Rust walkers it replaced on the repository's own files (about 700 Rust files, plus
the other languages' fixtures) before they were deleted; the byte-for-byte goldens (`chunk_golden.rs`) and the property
tests (`chunk_langs.rs`) pass unchanged. References come from each pack's `queries/tags.scm` (the grammars' own tags
queries; C and shell have small ones of ours), keeping the `@reference.*` matches.

## Fold queries: `queries/folds.scm`

What folds in a file, for the editor's folding and the minimap's fold marks, comes from the pack's `queries/folds.scm`.
Each capture is a node that folds from its first line to its last: `@fold.KIND` with KIND one of `function`, `class`,
`comment`, `import`, `test`, `region`, `cell` or `heading`, and plain `@fold` for a block (an `if`'s body, a call's
arguments, a list). A capture whose name starts with `_` only feeds a predicate; any other name is refused by the check.

- **One range a line.** A node within one line is no range. Of the ranges starting on one line the largest stays, and on a
  tie the more specific kind (the higher one in the list above, after `block`): `#[test] fn` and its body's block start on
  different lines, but `describe("…", () => {…})` is one node captured twice, and it stays a test.
- **Predicates.** `#eq?`, `#not-eq?`, `#any-of?`, `#match?` and `#not-match?` only, and a `#match?` regexp in the subset
  that Rust's regex reads and a portable client engine reads alike (`^`, `$`, classes, `*`, `+`, `?`, no `\d` or lookaround): the same query runs in the client's
  tree-sitter (for a buffer with a parser) and in the hub (for one without). A pattern with another predicate matches
  nothing in either.
- **Without a `folds.scm`.** The pack's `tags.scm` folds: each `@definition.KIND` capture becomes `@fold.function`
  (`function`, `method`, `macro`, `constructor`), `@fold.class` (`class`, `struct`, `interface`, `module`, `enum`,
  `union`, `trait`, `impl`, `namespace`, `type`) or `@fold`. A pack that has neither has no folds from its grammar; indentation folds it (the `indent` source).
- **Where it runs.** In a buffer with a tree-sitter parser, the client runs the query at each reparse over the changed ranges. For a file with no parser in the editor, the hub runs it (`hrafn::chunk::folds`; a fetched
  pack's in its parse worker, the `Folds` request) and sends the ranges as the minimap's `folds` layer, which the line model
  takes as its `hub` source.
- **Checking.** `every_pack_folds_scm_compiles_against_its_grammar` (in `hrafn`) compiles each built-in pack's query against
  its grammar and refuses an unknown capture or predicate; the conformance row `view/minimap-folds-per-language` pins each
  built-in language's ranges on a fixture (`test/conformance/fixtures/folds`).

The built-in packs' fold queries are drgnx's own; which nodes fold follows nvim-treesitter's `folds.scm` files
(Apache-2.0, `LICENSES/third-party/Apache-2.0.txt`).

## Inline values, origin trails and debug adapters from packs

What the debugger and the trails knew per language is the pack's:
- **`[inline]` (`functions`, `loops`, `names`)**: the node kinds inline values look for (the union over the built-in packs
  is what the hub's lists were).
- **`[origin]` (`decls`)**: the declaration templates (ast-grep, `{t}` the name) of the language's origin trails; a pack
  with an `[origin]` is a language trails work in, and its `files.extensions` say which files (Python's `decls = []` is
  empty).
- **`[[adapters]]`**: the debug adapters of the language (`skald::builtin`), and an installed or fixture pack's through
  `Table::with_pack`; a launch type another entry already serves stays with the first.
Probe families stay Rust, keyed by the adapter's id (design Q15).
  An adapter started by a language server uses `start.lsp_command`, with `fill` steps whose argument language
  has `${config:KEY}`, `${config:KEY?}` (null when missing), `${file}` and the brace words; an `into` entry may be
  `optional = true`. The `install` of such an adapter can be several `parts` (a JDK, a server, a plugin jar `file`),
  each pinned by hash. See "The `lsp-command` start kind" in `debugging.md`. A fetched pack may not use it.

## The hub's grammars: the pack registry

The hub links no grammar crate. Every parse site (the chunker and
its references, structural search, inline values, origin trails) asks `skald::registry` for a grammar by name. The
registry reads the lock's `[[grammars]]` (`drgnx.lock.toml` in the config folder), finds each library at
`<data>/grammars/NAME/COMMIT/libtree-sitter-NAME.so`, checks its hash against the lock's `lib_sha256` and its ABI
(at least 14), loads it and never drops it (a `Language`, a cached `Tree` or a `Query` may point into it). One path, no
fallback to a crate.

A grammar that is not built, does not match the lock or does not load is not an error the hub dies of: its files read as
text (no symbols, references or highlights), the first miss of each pack is one log line naming it, and `ratatoskr
doctor` prints `pack X not built (why)` and names the command below. The registry looks again on the next use, so a
grammar the lock names that is built after the hub started is found without a restart; a new lock is read at the next
start.

`drgnx packs install [PACK…]` installs them: it builds the grammars of the twelve packs the hub parses with (rust,
c, cpp, shell, python, javascript, typescript, tsx, go, java, csharp, elisp) and of the five packs for documents and
config files (toml, yaml, json, markdown, dockerfile), or of the packs named, with the pack job (git,
the network and a C compiler), puts the libraries in `<data>/grammars/NAME/COMMIT/` and writes the lock
`<config>/drgnx.lock.toml`. The lock's other grammars and its packs stay; a lock that does not read is refused and left
as it is, before anything is built. The lock is read again just before the write, under a file lock
(`drgnx.lock.toml.lock`), so two installs at the same time keep the grammars of both. A library is copied under a
temporary name and then renamed, so a running drgnx keeps the bytes of the library that it has open. With no `drgnx.lock.toml` it starts from an empty lock. When it ends it calls `search/packs-reload` on a running
hub, which reads the lock, the installed packs and the libraries again and takes the new parser set (nothing watches them; the
reload is explicit). Until it has run, code files read as text. A pack in the
lock's `removed_packs` is skipped by a plain `install`, and `drgnx doctor` says `pack X removed by you; ratatoskr
packs install X to get it back`; installing it by name forgets the record.

**The code index parses again when the grammars change.** Each store records the language stamp its rows were parsed
under (`hrafn::chunk::lang_stamp`: the packs, which grammars load, the language rules). The hub's tick, and the check
before a query, run tier 1 when the stamp moved, though no file changed (`hrafn::index::langs_stale`): after an install
and a hub restart, symbols, outlines and references come without an edit.

**Tests** parse with the same loader. `test/packs/hub-grammars.sh CACHE` builds the grammars of those twelve packs and of the five
document packs (toml, yaml, json, markdown, dockerfile) with the pack
job (`drgnx packs sync --builtin OUT [PACK...]`) into `CACHE/KEY` (KEY: a hash of their commits, tree hashes and
sources) and prints `DRGNX_PACK_LOCK` and `DRGNX_PACK_GRAMMARS`; before the hub installs anything, the registry reads
those two variables, in a test build only (feature `test-grammars` of `skald`, which the `test-hooks` of `ratatoskr`
and `muninn` turn on; a released binary reads the lock of the config folder and nothing else). An unchanged set of pins
reuses the folder; a pin change builds a new one. Run it in a container
(it needs network, git and a C compiler); `chunk_golden.rs` and the other Hrafn goldens run on these libraries, so a
golden that changes points at a pin or ABI mismatch between a pack and its mode's pin, not at the loader.

## C++

The `cpp` pack (`.cc .cpp .cxx .hpp .hh .h++`; a `.h` is C++ when its text is, `hrafn::files::looks_cpp`: the same rule for the index, the
debugger's inline values and search, in a pure C project or a mixed one) is Hrafn's `cpp` language: `queries/chunks.scm` makes classes,
structs, unions and namespaces (and `extern "C"` blocks) containers, so a class's inline members are methods and nested
types are members; `template <...>` is a wrapper, so a templated class or function is one form with its template line;
`c-declarator-name` finds the name of `Cache<V>::put` (`put`), `~Cache`, `operator==` and `T& f()`. `queries/tags.scm`
holds the references (calls, `new T`, base classes). `/** */` and `///` comments are the docs. The pack also carries its
`[inline]` lists (lambdas, range-for) and `[origin]` declarations, so inline values and origin trails work in C++;
debugging reuses lldb-dap and CodeLLDB by adapter id.

## C#

The `csharp` pack (`.cs`; grammar `c-sharp`, the commit its manifest pins) is Hrafn's `csharp` language:
`queries/chunks.scm` makes namespaces, classes, structs, interfaces and records containers, so a type's methods,
constructors, destructors, properties, events and nested types are members (a file-scoped `namespace N;` has no body, its
types sit at the top); delegates, enums and operators are symbols too. `queries/tags.scm` holds the references (calls,
`new T`, base types). `///` and `/** */` comments are the docs (the XML tags stay in the first line). The pack carries
its `[inline]` lists (local functions, lambdas, `foreach`) and `[origin]` declarations (`$TY {t} = $V;`; the store forms are
tried with a closing `;` too, since C# has no bare expression at the top). `[format]` names CSharpier
(`csharpier format --write-stdout`, a .NET tool the user installs, tested against 1.4.0; the marker files are `.csharpierrc*`).
The debugger is netcoredbg 3.2.0-1092 (`[[adapters]]`, launch types `coreclr` and `netcoredbg`): a pinned, hashed download
(linux-x64, linux-arm64, darwin-arm64) into the tools folder, started as `netcoredbg --interpreter=vscode`. It needs the
.NET runtime to run the program (`dotnet` on the PATH or `DOTNET_ROOT`); a build puts the dll in `bin/Debug/netN.0/`, which
the default launch configuration names. The live test (`csharp_breaks_steps_and_inspects_through_netcoredbg`, in the adapter
image whose .NET SDK is pinned by SHA-512 in `test/container/debug-adapters-image.sh`) breaks, steps and inspects.

## Fetched packs: the parse worker

A pack that is not built in brings a grammar library somebody else wrote. The hub never loads it: `hrafn::chunk::worker`
runs it in a worker process, `drgnx hrafn-parse --lib FILE --grammar NAME --sha256 HASH` (this binary again), which
checks the library's hash, loads it, builds the pack's `chunks.scm` and `tags.scm` (and its fold query: `folds.scm`, else
one from `tags.scm`; a fold query that does not build fails only the `Folds` requests), and answers requests until its stdin
ends. The tree never crosses the process: a request is one file (`path`, `text`, `budget`, at most 4 MiB), the answer is
its chunks, symbols and references. A file whose extension a fetched pack claims (`hrafn::chunk::worker::claims`; only
files no built-in language takes) goes through `chunk_file_refs` to the worker; every other outcome is the file read as text.

- **Protocol.** Length-prefixed JSON frames (`u32` big-endian, then the body) on stdin and stdout, nothing else. The reader
  refuses a length over the cap (32 MiB) before it allocates, reads the body in pieces, and calls a stream that ends inside a
  frame truncated; a fuzzed-stream test runs it over random bytes. The hub also checks what a worker says: chunk offsets
  inside the text, on character boundaries and in order, symbols pointing at chunks that exist, the id of the request.
- **Failure costs the worker.** A request has a deadline (20 s, set by the hub, not by the worker: a scanner that never
  returns cannot check a flag). A fault, a bad frame, a wrong answer or a missed deadline ends the process and its group, fails
  that file (it reads as text) and the next file starts a fresh worker; a fourth crash in 60 s (the supervisor's window of 3 restarts is the one count
  of crashes; an answer between two crashes does not end it) and the pack reads as text until its set is replaced or the hub restarts. The worker's state is
  one enum (`Idle`, `Live`, `Dead`, `Stopped`, each with a typed reason) moved by one `transition`. A reason, with the end of the worker's stderr, goes to the log once and to `drgnx doctor`
  (`pack X not built (why): its files read as text`).
- **The sandbox** (`parse_worker.rs`): Gleipnir's full tier, a spec with two read-only files (a copy of the library and this
  binary) and nothing else: no write root, no home, no session dir, no socket, `Net::None` (a network namespace with nothing
  in it, every TCP port denied), no environment but `PATH` and `LANG`, and `rlimits`: 1 GiB of address space and 64 open files
  (no core dump). **macOS:** Gleipnir refuses `rlimits` there (no helper sets them), so the macOS worker has the sandbox's
  file and network denials and the request deadline, and no memory cap. stdin is the pipe (a sandboxed one-shot gets `/dev/null`; the
  launcher turns that off for this). On the reduced tier, with no sandbox backend, or when the spec is refused, nothing is
  started and the pack reads as text with the reason in the doctor. `hrafn_parse_sandbox.rs` (the sandbox lane, `ctr.sh
  --sandbox`) runs the worker in the real sandbox: its answer equals the in-process chunker's, and a `probe` grammar that
  tries on load to write beside itself and in `/etc`, `/usr` and `/var/tmp`, to read a secret file and to connect to a TCP
  port and a Unix socket the test serves, gets nowhere (its control, started plainly, reaches them). A `/var/tmp` write
  succeeds inside the sandbox and goes to a private tmpfs; the test checks the outside for files; a 2 GiB `mmap` fails.
- **Between two requests** the hub stops a fetched pack's worker (`SIGSTOP`) after it read the answer, and continues
  it before the next request: no thread of the library uses the processor between them. A caller with many files holds
  the workers at work (`ParserSet::at_work`), so a pass or a search costs one stop for each pack. An end needs no
  continue: `SIGKILL` ends a stopped process.
- **The worker's own filter** (`gleipnir::seccomp::refuse_new_processes`, set before the library loads, on Linux): it
  starts no program and no process, and it cannot continue itself after the hub stopped it. Refused: `SIGCONT` as the
  signal of each call that sends one, `timer_create` and `mq_notify` (their signal is in memory, which no filter reads),
  `fcntl(F_SETSIG)`, `prctl(PR_SET_PDEATHSIG)`, and the `ioctl`s that unlock a pseudo-terminal or take a controlling
  terminal (a hangup sends `SIGCONT`). The 32-bit entry and x32 kill the process. `abort` works.
- **Where the packs come from.** At start the hub reads the records of the installed packs (`parse_worker::fetched`):
  the installed packs the built-in set lacks, with `hrafn.chunks` (and `queries/tags.scm` unless `hrafn.tags` says another),
  a built library that the record hashes. The language stamp includes each one (library hash, extensions, queries), so installing,
  updating or removing a pack parses a project's files again.
- **Tests.** `test/packs/hub-grammars.sh` also builds three fixture grammars from the JSON grammar: `loopy` (spins on the
  first token), `crashy` (faults on it) and `probe`; `hrafn_parse.rs` starts the real worker (equals the in-process
  chunker; a wrong hash is refused; `crashy` and `loopy` cost the worker and never the caller, the spinner is killed at the
  deadline); `fetched_pack.rs` checks the chunker's side (the worker's answer, a refused launcher, the stamp).

**What the worker does for the other parse sites (Task 6b-2).** Besides `chunk`, a request can be `find` (a structural
pattern, ast-grep's syntax, in a file: the Search view's Pattern toggle sends each file of a fetched pack to its worker and
reads back the matches) and `scan` (the names inline values show at a stopped row: the tree walk of `hrafn::inline_scan`,
the same function the debugger runs for a built-in language, with the pack's `[inline]` node kinds; the matching of the
frame's variables and the lines drawn stay the hub's). The pack's `hrafn.sigil` is its metavariable character. A
pattern the pack's grammar refuses comes back as the pattern's error (the worker and the pack are not struck for it). The
hub checks these answers like the chunks: match spans inside the text on character boundaries, lines the file's, a bounded
number of bounded captures; names on rows of the file. Origin trails (`debug::origin`) keep their per-language Rust path
for the built-in languages and do not reach a fetched pack's grammar yet.

## The language stamp

The code index records the stamp the files were parsed under (`hrafn::chunk::lang_stamp`: a hash of every tree-sitter
language's pack data, its manifest, `chunks.scm` and `tags.scm`, and whether its grammar is built). When it moves (a
pack changed, a grammar was built after the hub indexed the files as text, or one went missing), the next refresh parses
every file again; a chunk whose text did not change keeps its key and so its vector, so nothing is embedded twice.

## Comment signs

The table `[comments]` of a language part says the sign before a comment line (`line`) and the two signs round a
block (`block`). The command `edit.toggle-comment` reads it from the built-in packs.
