# The git bridge (`bru`)

`bru` connects a stream (`docs/develop/streams.md`) to git. It holds no state: the owner of the store calls it.

## Out

- `snapshot(repo, store, stream, parent, msg)` writes one commit. Its tree holds the files of the stream, byte for byte.
  The tree is built here and written as git objects. No ref, index or work tree changes. A file has the mode of a
  plain blob: a stream holds no executable bit.
- `mirror(repo, store, stream, slug)` updates `refs/heads/stream/<slug>` and no other ref. Each new commit has the
  last one of the ref as its parent. When the files did not change, the ref stays.
  A slug is plain: letters, digits, `.`, `_` and `-`; it does not start with `.` or `-`, has no `..`, and does not
  end with `.lock` or `.`. Any other slug is refused.
- `push_mirror(repo, slug, remote)` pushes that one ref. `remote` is the value of the setting
  `streams.mirror-remote`:
  - `None` (the default): nothing leaves the machine, and the answer is `Pushed::LocalOnly`.
  - A name: it must be a remote of the repository, or the call is refused. The call pushes only to that remote.
  - Before the push, the repository's own `pre-commit` hook runs (the leak rules of the repository; spec §5). It
    gets `BRU_MIRROR_REF` and `BRU_MIRROR_COMMIT` in its environment, and the repository as `GIT_DIR`. A non-zero exit
    refuses the push, and the answer holds the hook's stderr. A repository with no such hook has no leak rules to run.
  - The hook and git both run through `draugr` (trusted git, no hooks of git itself, no prompt).

Bytes are held exactly. A file that is not UTF-8 is a document held as bytes: one char for each byte (U+0000 to
U+00FF), so it diffs and merges like text and comes back byte for byte. CRLF is ordinary text.

The hub calls `push_mirror` only as the `PushMirror` effect of the stream's state transition (`streams.md`).

## In

- `ingest_dir(b, store, stream, root, paths, by)` reads the files `paths` (relative to `root`) and writes the
  difference to the stream as events of `by.writer`, against the text at `by.seen`, with the cause `by.cause`.
  `ingest_files` takes the bytes from the caller in place of `root` and `paths`.
- `ingest_commit(store, stream, repo, commit)` does the same for the files of a commit, against the stream now. Each
  file of the stream that the commit has not is removed. A commit that the stream already holds adds no event.
- The diff is by lines first (Myers, `similar`), then trimmed to the chars that differ, so an edit is as small as the
  change.
- **The race rule.** An outside tool read the files when they were materialised, at the version `seen`. The user may
  type after that. The diff is against the text of the document at `seen`, and its events name the document's events at
  `seen` as their parents. So the events are concurrent with the user's later edits, and the merge keeps both. No
  keystroke is lost.
- A UTF-8 document that a tool rewrites as non-UTF-8 becomes a new document held as bytes: a `Remove` and a `Create`
  with `bytes`. The path is in `Ingested::became_bytes`. Nothing is read lossy.
- Writers are made once and are named: `outside:<tool>` (kind `Outside`) and `git:<commit id>` (kind `Git`).
- `materialise(store, stream, root)` writes the files of the stream under `root`. It writes only the files whose bytes
  differ, each through a temporary file and a rename (`eitri`). It removes the files of documents that the stream
  removed or renamed. It is safe to run again: the second run writes nothing. `Written::at` is the version of the
  stream that the folder holds; the owner records it as the `seen` version of the next ingest.
