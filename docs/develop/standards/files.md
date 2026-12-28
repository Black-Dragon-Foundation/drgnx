# Files

**The rule.** A file is written through `eitri`: `eitri::replace_file(path, bytes)` for an absolute path,
`eitri::write_regular(dir, rel, bytes, mode)` beneath a directory held open. Reads of a file a user or an agent can
change go through `eitri::read_regular` (bounded, regular files only). `std::fs::write`, `read`, `read_to_string`, `read_dir`,
`read_link`, `metadata`, `symlink_metadata`, `exists`, `canonicalize`, `copy`, `hard_link`, `set_permissions`,
`create_dir`, `create_dir_all`, `remove_file`, `remove_dir`, `remove_dir_all`, `rename`, `File::create`, `File::open`,
`OpenOptions::open` and `std::os::unix::fs::symlink` are not used outside `eitri` (see `eitri::fs`, below).

**Doing it right.**

```rust
eitri::replace_file(&stig::state().join("session.json"), &bytes)?;
```

- `replace_file` writes a temporary file beside the target, `fsync`s it and renames it over the target through the
  parent's descriptor. A reader sees the old bytes or the new ones, never a part; a link at the target is replaced,
  never followed, and a link in a parent is refused; an existing file keeps its mode; on any error the old file is
  left whole and no temporary file remains.
- A writer that is killed, or a power loss, leaves its temporary file (`.eitri-<16 hex>`). `eitri::sweep_temps(dir)` removes
  those in one directory whose writer is gone: a writer holds a shared `flock` on its file from its making to its rename, so
  the sweep never takes the file of a live one. The owner of a directory calls it at its start (the runner folder:
  `sleipnir::sync::guard`).

- `eitri::rename_dir(from, to)` moves a directory, and `eitri::rename_file(from, to)` a file too large to rewrite (both
  parents opened with `open_path`; a link as `from`, even to a directory, is refused; both parents are synced).
- `eitri::exchange(a, b)` swaps two regular files in one step (Linux `renameat2(RENAME_EXCHANGE)`, macOS
  `renameatx_np(RENAME_SWAP)`): a writer that swaps its new bytes in finds the bytes it displaced at its temporary
  name, so a save that raced it is never lost (the hub's record mirrors). A link on either side is refused, a missing
  file is an error, and where the call is missing `Unsupported` names it: there is no rename fallback.
- `eitri::rename_new(from, to)` renames a regular file only when nothing has the name `to` (Linux
  `renameat2(RENAME_NOREPLACE)`, macOS `renameatx_np(RENAME_EXCL)`): `true` when it did, `false` when the name is taken,
  and then nothing moved. A file system without the call gets a hard link and the removal of `from`; where it has no hard
  links either, `Unsupported` says so. There is no plain rename, which would replace what the user made in that moment.
- `eitri::create_new(abs, mode)` makes an empty file with exactly `mode` for another program to fill (a database):
  `true` when made, `false` when the name was taken (not touched, a link not followed).
- `eitri::open_lock(abs, mode)` opens (making it with `mode` when absent, never truncating) the regular file a lock is
  taken on (`File::try_lock`); a link at the name or in a parent is refused. Its answer is an `eitri::LockFile`: the
  drop unlocks the file, not only closes it, because a child between its start and its `exec` has a copy of the
  descriptor, which would keep the lock.
- `eitri::claim` (`take`, `probe`): the one way a maker or reader shows that it lives. `take(path)` holds a shared
  `flock` on a file or a folder (made with `0600` when a file is missing) and checks that the path still names the locked
  inode (`ClaimError::Replaced`); `probe(path)` is a non-blocking exclusive lock let go at once: `Live`, `Dead` or `Gone`.
  The kernel ends a lock with its process, so no pid, no heartbeat and no timer. The end of a claim unlocks the file as a
  `LockFile` does (`Claim::keep_on_exec` keeps a claim through an `exec` of its own process). The claim paths of the runner's items are
  `sleipnir::sync::guard::claim_path`. `hold(path)` is the exclusive lock that waits until every other holder lets go:
  the one writer of what the path names (a runner's mirror, `sleipnir::sync::mirror::Mirror::writer`).
- `eitri::replace_file_mode(abs, bytes, mode)` is `replace_file` for a private file (a token, a key): the new file has
  `mode`, whatever the old one had. `eitri::create_exclusive(abs, mode)` makes a new file and opens it for the caller
  to stream into (an existing name, a link included, is `AlreadyExists` and not touched).
- `eitri::open_read(abs)` opens a regular file for reading (a link anywhere, or a FIFO, is refused);
  `eitri::open_following(path)` opens for reading without waiting and follows links, for a file the user links on
  purpose (a settings file in a dotfiles repository, a notebook): the caller checks `metadata()` of what it opened.
- A file read goes through `eitri::read_file(abs, cap)` / `eitri::read_string(abs, cap)` (an absolute path, at most
  `cap` bytes, regular files only, a link in any component refused: `/proc/self` is a link, so a process reads
  `/proc/<its pid>/…`). `eitri::SMALL_FILE` (16 MiB) is the cap for a small state file or a `/proc` or `/sys` figure.
  A test that needs a file other code will write to makes it with `tempfile`.
- Kernel pseudo-filesystems are not hub files: their links are the kernel's own (`/sys/class/drm/card0`, its `device`,
  `/sys/class/power_supply/AC`, `/sys/class/kfd/kfd` are all links into `/sys/devices`). They are read with
  `eitri::read_under(root, path, cap)` / `read_under_string` (`stofn::fsio::read_sys_to_string(root, path)` for the
  `io::Result` shape): the path is resolved first and must still be inside `root` (`/sys`, `/proc`, or a test's
  stand-in tree), else `Escapes`. A hub file never goes through it.

**Trees.** A folder is sized and removed by one walk each, so no cleanup follows a link or leaves its root:

- `eitri::tree_blocks(root, out_of_time)` sizes a tree as the disk holds it (`st_blocks` × 512, so a sparse file
  counts what it uses). No link is followed: a link counts its own blocks. `out_of_time` is asked between entries (a
  time budget); once it says so the walk stops and the answer is marked incomplete. A root that is gone is 0.
- `eitri::remove_tree(root, rel)` removes `root/rel` whole: each folder on the way opened with `O_NOFOLLOW`, a link
  inside unlinked as a link, a read-only folder made writable by its owner to be emptied.

The scanner rule `no-tree-walk` refuses `.blocks()` in a file that brings in `MetadataExt` outside `eitri`: a size walk
of its own.

**`eitri::sync`** is the one flush of a file or a folder to the disk outside `eitri`'s own writes: `file` (`fsync`), `data`
(`fdatasync`, for a file that only grows), `fd` (a descriptor), `dir` (so a rename survives a crash) and the async forms
`file_async` and `data_async`, which run on the `FS` class. Each takes the blocking token: a flush waits for the disk, so it
belongs on a thread that may wait, never on a request or control path. The scanner rule `no-fsync-outside-owner` refuses
`.sync_all()`, `.sync_data()` (with no argument) and a call of `fsync`, `fdatasync` or `syncfs` outside `eitri`. A store's
WAL is flushed only by `urdr`'s sync thread (`docs/develop/standards/store.md`, "One checkpoint policy").

**One caller.** `eitri::sync_fs` (one `syncfs`) writes every dirty page of the file system, so its time follows what every
other writer left: 90 s for a merge of 76 entries and 201 s for one artifact commit under a build's writes (desktop,
2026-12-21 and 22). The table's `[[one_caller]]` row names the one function that may call it (the runner's quiet-band
sync, `sync_durable`, only when it can't flush its folders' files one by one), and the scanner rule `one-caller` refuses every other call in every crate but `eitri` (a test's call
is no finding). A path that needs its own writes durable flushes their data (`eitri::sync::data`, its own pages only) and
commits its renames (`eitri::commit_metadata`). A new API of that kind gets its own row.
An API with a few real callers has a row for each: `Home::found`, which only a search for a project calls
([records](../records.md), "The project of a record").

**`eitri::fs`** is the same calls in the `io::Result` form, for code that reports `std::io::Error`: `write`, `write_mode`
(a private file; the new file has exactly the mode), `write_in_place` (a file a lock is held on), `write_via` (the caller
names the temporary), `write_atomic`, `read`, `read_to_string`, `read_sys_to_string`, `rename`, `append` and
`write_pipe`. Every one writes whole or not at all. Beside them are the calls of `std::fs` that block, one for one, with
`std`'s meaning (a stat and `canonicalize` follow a link; a remove never does): `create_dir`, `create_dir_all`,
`remove_file`, `remove_dir`, `remove_dir_all`, `metadata`, `symlink_metadata`, `exists`, `read_dir` (the whole folder
at once: `Entries`), `read_link`, `canonicalize`, `set_permissions`, `copy`, `hard_link`, `symlink` and `open`. Each
takes the token and has an `_async` form; the `std::fs` function of the same name is banned outside `eitri` (and
`hlaup`), so a call that waits on the disk always names the thread that may wait. The same questions asked of a path
are banned as methods (`Path::exists`, `try_exists`, `is_dir`, `is_file`, `is_symlink`, `metadata`, `symlink_metadata`,
`canonicalize`, `read_dir`, `read_link`; `PathBuf` reaches them by deref): `eitri::fs::present`, `is_dir`, `is_file`
and `is_symlink` answer with a `bool` as the methods do (a path that cannot be told is no), and the other forms are the
functions above with the path first. `ReadDir::next` needs no entry: only a banned call makes a `ReadDir`, and
`eitri::fs::read_dir` gives the entries read whole. The wasm plugin guests (`crates/hub/plugins/fixtures`, a separate
target, not a workspace crate) are outside this rule: a guest runs in a sandbox with no host disk, and eitri cannot
build for it. A `File` that `open` returns is the
caller's: its reads go on a thread that may wait. With the feature `test-support`, `eitri::fs::disk::slow(path)` holds
a call on that path until the test releases it (a slow disk, deterministically; one path per process).

**Enforced by:** clippy's `disallowed-methods` on the `std::fs` calls above, and the scanner's `no-tree-walk` and `no-fsync-outside-owner`. Owner: `eitri` (in `crates/hub/eitri`
until it moves into `crates/std`), with `hlaup` as co-owner: it creates the files a program writes and then runs, with a
private descriptor table (a rename keeps the same file, so `replace_file` cannot give that), and `saman` as co-owner: its own
helpers call `std::fs` where the token is made (`co_owners` in `standards.toml`). Conformance: `crates/hub/eitri/tests/conformance.rs` (a planted link; a full disk
from `RLIMIT_FSIZE`).

**Why.** An in-place write that fails halfway leaves a truncated file, and a write through a planted link lets a
process overwrite a file it was never given. Both have happened to tools like this one.

## The safe write

**The rule.** A file of a project is replaced only when it holds the text that the caller saw. The call is
`eitri::safe::write(b, &Request { path, expected, new, mode, op, root })`: `expected` is the SHA-256
(`eitri::safe::id`) of the text that the caller read, or none when there must be no file; `new` is the new bytes, or
none to remove the file; `op` names the write in its record. The editor's save, `tx commit`, the hub's writes into a
file (paired agents, Replace in Search), the finish of a revert, the patch that a runner returns, the notebook's save
and `drgnx agents setup` all use it.

**The order of one write.** The lock of the path (`flock`, held to the end); the new text in a side file; an intent
record (operation, branch, the two ids, path); one look for a program that writes the file, and the compare; the atomic
exchange of the two names; one look at the displaced file; then the side file and the record go, and the folders are
synced. A displaced file with another text, or with a writer, is exchanged back. No step waits for another program. A
write that a crash cut short is brought to its end by the next write of the same path, or when the project is opened
(`eitri::safe::recover_checkout`, from a subfolder of the checkout or with no git too): it ends done or refused. Where
no git folder holds the records, the folders are searched after the open is answered, on the same file system only.

**What a recovery removes.** It does not guess what the dead write did. It removes a side file only when its text is
the text that the path holds now, or when it is the text that the write expected and the path holds the new text.
Every other text goes to `kept/` and is named. A crash before the exchange so leaves one kept text: the new text,
which no file holds.

**Delete.** One function answers "may this file be deleted?" for each file that can hold a text of the user (the side
file, the displaced file, a mirror's swap file): `eitri::safe::dispose`. It looks for a writer, then reads. It removes
the file only when the caller can spare that text and no program can write the file. In each other case the file itself
moves to the kept texts, so what a program writes into it later is not lost. No other code removes such a file.

**Where the files are.** In the checkout's git folder, under `drgnx/` (`<hash>.side`, `.intent`, `.lock`, and
`kept/`), so `git status` and `git clean` do not see them. Outside a repository, or when the git folder is on another
file system than the file or takes no file, they are beside the file as `.NAME.drgnx-save`, `-intent` and `-kept-…`
(`eitri::safe::is_side` names them).

**Open writers.** A program that has the file open for writing may write into it later. On Linux the write asks for a
read lease (`F_SETLEASE`): it is granted only when nothing has the file open for writing. Where a program writes the
file, the write is refused (`OpenForWriting`). Where the system cannot tell (a file of another owner, a file system
without leases), and always on macOS (not tested), the displaced file is kept in `kept/`.

**What grows.** `kept/` (or the `-kept-…` files beside the file) grows with each text that was set aside. Where the
system cannot tell who writes a file, each save of that file adds the displaced file there. drgnx tells of it only when
its text is not the one that the user saved over. Nothing removes these files: the user can, when no program writes
them.

**Refused.** `Refused` holds the path, the reason (`ChangedBefore`, `ChangedAtTheWrite`, `OpenForWriting`, `Gone`,
`Io`), the id that the caller expected, the id that the file holds now, the files where another text is kept, and
whether the new text is at the path (`written`). The caller keeps its own text. To try again, it reads the file again
and writes against that text. A write with `written` set is a write: a caller counts the file and gives its undo. A
write that was done can still have set a text aside: `Done::into_parts` gives those files, and each caller passes
`eitri::safe::kept_note` on to the person or the agent: the editor as a notice, an agent in its step, Replace and
revert in their lists, a notebook in its kernel log, `drgnx agents setup` in its output, a recovery as a notice of the
project.

A kill between the move of a text to `kept/` and the answer leaves the text there with no notice.

**Limits.** A link is followed only when its target is inside `root` (else the checkout). A refusal of a link out of
the project names the link and the file, and says to open that file. The written file is a new file: a hard link to
the old one keeps the old text, and extended attributes that cannot be copied are named in `Done::into_parts`.

**Enforced by:** the scanner rule `project-write-past-safe-write`: in the modules of `[project_writes] files`
(`standards.toml`) a write that does not compare (`apis`) is a finding, in every crate; in the files of
`[project_writes.removal]` a removal is a finding outside `fns`, and a rename, an exchange or a write (`moves`)
outside `movers`. A finding is a call or the function as a value, also by `crate::` or by an `as` name; a test's is
not. A module that begins to write files of a project is added to `files` in the same change. Tests:
`crates/hub/eitri/src/safe/tests.rs` (crashes at each step, random writers, and two older forms that must lose a
text) and `safe/tests/orders.rs` (each order of one write or removal, another program, and two recoveries).

**Enforced by:** the scanner rule `project-write-past-safe-write`: in the modules of `[project_writes] files`
(`standards.toml`) a call of a write that does not compare (`apis`) is a finding, in every crate; in the files of
`[project_writes.removal]` a call that removes a file is a finding outside the one function; a test's call is not. A
module that begins to write files of a project is added to `files` in the same change. Tests:
`crates/hub/eitri/src/safe/tests.rs` (crashes at each step, random writers, and two older forms that must lose a
text).
