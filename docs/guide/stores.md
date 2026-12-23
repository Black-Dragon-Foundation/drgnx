# Store files: updates, backups and fixes

drgnx keeps its data in a few SQLite files: your records and notes (`work.db`), your edit histories, the hub's runtime
state (`runtime.db`), the jobs and the runners' data (`jobs.db`, split from `runtime.db` at its step 12; the update backs
it up like `runtime.db`), what you decided (`decisions.db`: your settings sets, your budgets and your plugin approvals,
and `search.db`: your search consents), which an update moves forward and never makes again, and indexes that drgnx can make again (the code index, the vector cache, the commit and session histories). One
part of the hub, the schema manager, opens every one of them. It never changes a file without a backup first, and it
never deletes your only copy of anything.

## What happens at an update

When a new version changes how a file is built, the hub moves the file forward at its next start:

| The file is | The hub |
|---|---|
| not there | makes it |
| the same version | opens it and writes nothing |
| older, and the version is known | backs it up, then moves it forward in one step; a failed step changes nothing |
| older than the oldest version it can move forward from | backs it up and makes it again (records and runtime state), or makes it again with no backup (indexes: they are read again from your files) |
| newer than this program (after `ratatoskr update --back`) | leaves a file of your records or histories alone and does not serve it; backs up and makes again the runtime state; makes an index again |

Backups are in `<data>/backup/pre-<commit>/`, one folder for each version of the program, with the path of the file below
it. `ratatoskr doctor` lists each file that was moved forward, made again or refused, with the backup's place.

## A file the hub refuses

Your records (`work.db`) and your edit histories are never made again by the hub's own start. If the hub refuses one,
`ratatoskr doctor` says so and what to do:

- `ratatoskr update --back` puts the older program back, which opens a newer file.
- `ratatoskr store reset work.db` backs the file up, then makes it again. The records are read again from the documents
  in your project folders; what only the file held is in the backup.
- `ratatoskr store restore work.db FILE` backs the file up, then puts the copy FILE in its place (a backup from the folder
  above, or a copy you made). FILE must pass a full check, or nothing changes.

Each time, both commands keep the file they replace in a new file under `<data>/backup/replaced/`: `work.db.1`, then
`work.db.2`, and for a file of the state folder its path too (`drgnx/hub/jobs.db.1`). The file is kept as it was, with its
`-wal` and `-shm`, also when it cannot be read; `store restore` then says "not checked". No update and no later command
removes these files: delete them yourself when you do not need them.

Both commands, and `ratatoskr store apply`, hold the hub's lock for the whole change: they refuse while a hub runs
(`ratatoskr stop` first), and no hub starts until they end. They ask once, on a terminal; off a terminal they need `--yes`.

## A damaged row in `jobs.db`

One row that cannot be read does not stop the hub or the runners. The hub leaves the row in the file, goes on with a safe
value, and says it once at each start in its log, with the table and the key: a runner whose health is lost is checked again
before it gets a job, an allow-list that is lost allows nothing until you set it again ([Jobs](jobs.md)), and a pinned
artifact stays pinned.

Two numbers are the exception, the `epoch` and the version of the store. When one of them cannot be read, the hub starts and
its runners stay down. Each command for them says the reason and the two ways back: `ratatoskr update --back`, or
`ratatoskr store restore jobs.db FILE` with your last backup from the folder above.

## `jobs.db` missing at a start

When `jobs.db` is not there at a start of the hub, and a hub ran on this machine before, the hub makes an empty one and its
runners work. The jobs, the pass records and the allow-lists of the old file are not in it. The hub says so once in its log,
and `ratatoskr status` shows it until the hub ends. To get the old file back: `ratatoskr stop`, `ratatoskr store restore
jobs.db FILE` with your last backup, then `ratatoskr ensure`. The first start on a machine says nothing.

## `jobs.db` moved or replaced while the hub runs

Do not move or replace a store file while the hub runs. If it occurs with `jobs.db`, the hub sees it at its next write to
the file. It then writes nothing more, does not touch the file that is at the path now, and makes no new one. The hub goes
on, and its runners stay down: each command for them, and `ratatoskr status`, says the reason. A job result that was not
saved is not lost: its runner keeps it and sends it again after the restart.

- **You moved the file:** put the moved file back at its path, then `ratatoskr stop` and `ratatoskr ensure`. Take the moved
  file and not an older copy, because the hub's writes between the move and the stop of the runners are in the moved file.
- **The file is lost:** `ratatoskr stop`, `ratatoskr store restore jobs.db FILE` with your last backup, then
  `ratatoskr ensure`. Another file at that path is backed up first. If a client started the hub again in between,
  `store restore` refuses and changes nothing: stop the hub and give the command again.

Use `store restore` for each file that is not the moved one, never a plain copy: the old `jobs.db-wal` can still be at the
path, and beside another file it damages that file. `store restore` removes it first.
