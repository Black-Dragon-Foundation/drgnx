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
  above, or a copy you made).

Both commands, and `ratatoskr store apply`, hold the hub's lock for the whole change: they refuse while a hub runs
(`ratatoskr stop` first), and no hub starts until they end. They ask once, on a terminal; off a terminal they need `--yes`.
