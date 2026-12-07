# Installing and updating

One command installs a new build of the hub and moves its stores to it: `ratatoskr update`. It keeps the build that
ran before, so `ratatoskr update --back` returns to it.

## The install

Everything is in your data folder:

- `versions/COMMIT-BUILD/`: one folder per build. It holds `bin/ratatoskr`, the runners' `bundle/` and a
  `manifest.json` (the commit, the protocol numbers and a checksum of each file).
- `current` and `previous`: links to two of those folders. An update changes them with one rename each.
- `bin/ratatoskr`: the path you run. It leads through `current`, so a swap changes what it starts.
- `backup/pre-COMMIT/`: copies of the source stores the update changed.
- `update.lock`: held while an update runs.

## Look first: `ratatoskr store plan`

`ratatoskr store plan` (`--json` for a machine) lists what the new build would do to each store file: make it, keep it,
migrate it by N steps, rebuild it, or refuse it because the file is newer than the build. It also gives the space the
backups need. It writes nothing. A plan whose backups do not fit exits with 5. A row that would lose data starts with
`WARNING`.

## Update

```
ratatoskr update [--commit C | --from DIR] [--force] [--accept-loss] [--wait MIN] [--runners now|later] [--json]
```

The steps, in order:

1. Take the lock. A second update exits with 3 and names the first one's process.
2. Choose the commit. The default is the one your tree is on. A commit with no green record is refused (exit 2)
   unless you pass `--force`, which prints a warning. The running hub is asked `jobs green COMMIT`. A hub older than
   this build cannot freeze a commit: it answers for a worktree only. Then the update asks again with the folder it
   runs in, when that folder is a git worktree whose HEAD is the commit and which has no change. Otherwise it stops
   (exit 2) and says to run the update in such a worktree, or to pass `--force`. A hub of this build answers by commit.
3. Build it and put it in `versions/`, or take `--from DIR`, a folder made by `xtask/runner-bundle.sh --install`.
   The files are checked against the manifest.
4. Plan the stores, as `store plan` does. The plan shows a loss of data as a warning. Without `--accept-loss` (or a
   yes at the terminal) the update stops with 2 and changes nothing.
5. Wait until no session is in a turn, up to `--wait` (30 minutes). If a session is still busy, the update exits with 4
   and names it. Until here the install is as it was.
6. Stop the hub, and wait for its lock on the stores. A hub runs when its lock is held, whatever its `status` says: a
   hub of an older build, whose `status` this build cannot read, is stopped too.
7. Copy the source stores that change to `backup/pre-COMMIT/`. Then migrate them with the new build.
8. Swap `current`: `previous` becomes the old build. An install made before `versions/` has a plain file
   `bin/ratatoskr` and a `bundle/` folder beside it. The first update copies them to `versions/` as the old build
   (named by what the old binary says it is, or `flat`), so `previous` exists and `--back` works. Your own `*.bak-*`
   copies are not part of that version, and no update removes them.
9. Start the hub from the new build and check that it runs this commit and opened every store.
10. If the check fails, the update rolls back (exit 6): the old build is current again, the migrated source stores are
    put back from the backup, and the hub starts from the old build. Writes made to those stores after the backup are
    lost, and the update says which files.
11. Upgrade the runners one at a time (`--runners now`, the default). A runner that fails is named: it takes no jobs
    until `drgnx runner upgrade NAME` works. With `--runners later` each runner gets the bundle at its next link.
12. Clean up (below) and report. A warning count shows at the end.

## runtime.db step 9

The first update to this step deletes the old eviction events, the repeats of refused evictions and the inputs of ended
jobs from `runtime.db`. The hub no longer reads them at its start, so its memory use falls at once. The file keeps its
size: the schema manager has no after-commit action for `VACUUM`. To get the disk space back, stop the hub and run
`sqlite3 runtime.db vacuum` in the hub folder (the file went from about 2.2 GB to about 0.5 GB in the test case).

## Going back: `ratatoskr update --back`

`--back` swaps `current` and `previous`, puts back the source stores from `backup/pre-COMMIT/` and starts the older
build. Every write to those stores since the update is lost, so it needs `--accept-loss` when no terminal is there.

## What is kept

After an update, the clean step keeps `current`, `previous` and the three newest other builds, and the three newest
backup sets. It also deletes the oldest backup set while the sets use more than 5 GiB (it never deletes the last one).
The first run also removes the debris the old updater left (`pre-*` and `aside-*` folders, and old search and work
databases). It lists each path first, and does it once. The clean step removes only what an update made or left: your
own `*.bak-*` copies of the binary and the bundle stay.

## A hub of another build

A hub whose bundle folder holds another commit or runner protocol than its own copies no files to a runner. It logs
an error, and `drgnx runner list` shows "run ratatoskr update". A runner that speaks another runner protocol stays
linked and takes no job: its row reads `old protocol N (hub M): drgnx runner upgrade NAME`.
