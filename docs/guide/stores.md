# Store files: updates, backups and fixes

drgnx keeps its data in a few SQLite files: your records and notes (`work.db`), your edit histories, the hub's runtime
state (`runtime.db`), the jobs and the runners' data (`jobs.db`, split from `runtime.db` at its step 12; the update backs
it up like `runtime.db`), what you decided (`decisions.db`: your settings sets, your budgets and your plugin approvals,
and `search.db`: your search consents), which an update moves forward and never makes again, and indexes that drgnx can make again (the code index, the vector cache, the commit and session histories). One
part of the hub, the schema manager, opens every one of them. It never changes a file without a backup first, and it
never deletes your only copy of anything.

## The files of agents

The folder `hub/agent-files` of drgnx's state folder holds the conversations of agent programs: for each session, the
files that its program writes. They are your data. A restart of the computer keeps them, and "Delete" of the
conversation removes them. When the hub cannot keep such a file, `drgnx doctor` says which session it is.

## What happens at an update

Only `drgnx update` changes the layout of your records, histories and runtime state. It does not change a file where it
is: it copies the store into a new folder, `stores/NAME.N/` under your data folder or under `<state>/hub/`, and the new
version moves the copy forward. The old folder stays as it was until the new version passed its check. A record, the
state file `<data>/install.json`, says which folder each version uses. When a new version changes how a file is built:

| The file is | At `drgnx update` | At a start of the hub |
|---|---|---|
| not there | makes it | makes it, unless the record says that it must be there |
| the same version | keeps it and writes nothing | opens it and writes nothing |
| older, and the version is known | copies it, then moves the copy forward in one step; a failed step changes nothing | refuses it: only `drgnx update` changes it |
| older than the oldest version it can move forward from, or unreadable | with your yes (or `--accept-loss`), backs it up and makes it again | refuses it (records and runtime state); makes an index again |
| newer than this program | refuses your records and histories; backs up and makes again the runtime state; makes an index again | refuses your records, histories and runtime state; makes an index again |

Indexes are read again from your files, so they are not copied. `drgnx doctor` lists each file that was made again or
refused.

## Text that you removed

An older store folder is a copy of your data as it was. A text that you remove later (`drgnx graph excise`, a
personal-notes opt-in that you take away, a new deny entry) stays in that copy until the next checked `drgnx update`
removes the folder, when no version needs it. A folder that a program wrote to or has open, or that the record of the
install does not list, stays until you delete it yourself. drgnx names each such file: in the answer of
`drgnx graph excise`, in the hub's answer to `graph/privacy`, and in the notice of a change of your lists (a count,
with no path).

Of the older folders, only `work.db` can be removed sooner, and only one that no newer work can be in:
`drgnx graph excise --rotate-backups` offers to delete the `work.db` of the version before, when it holds the excised
text (the command says it first: `drgnx update --back` is then not possible), and of a folder that the record lists as
left and that no version needs. It never removes the version that `--back` left, a folder that the record does not
list, or one that was written to after it was left: the answer names it. No command removes a file of the older folders
of the other stores or of the edit histories sooner.

The excise itself deletes no backup. With `--rotate-backups`, the command then prints each backup that holds the text
and asks before it deletes them. A file under `<data>/backup/replaced/` is marked, because it can be the only whole
copy of a file that drgnx replaced. An export is your own file: it is named and never deleted. With no terminal,
`--rotate-backups` is refused unless you also give `--delete-copies`; `--yes` is not enough.

`--delete-copies` also works without `--rotate-backups`: it deletes the backups that the command names, and asks no
question. A backup that was written or made again after the command named it is kept. When a named backup stays, the
command says which files are gone and which stay.

## A file the hub refuses

Your records (`work.db`) and your edit histories are never made again by the hub's own start. If the hub refuses one,
`drgnx doctor` says so and what to do:

- `drgnx update` moves an older file to this program. When this version is installed already, `drgnx store apply` does it.
- `drgnx update --back` goes back to the version before, with its own copy of the stores.
- `drgnx store reset work.db` backs the file up, then makes it again. The records are read again from the documents
  in your project folders; what only the file held is in the backup.
- `drgnx store restore work.db FILE` backs the file up, then puts the copy FILE in its place (a backup from the folder
  above, or a copy you made). FILE must pass a full check, or nothing changes.

Each time, both commands keep the file they replace in a new file under `<data>/backup/replaced/`: `work.db.1`, then
`work.db.2`, and for a file of the state folder its path too (`drgnx/hub/jobs.db.1`). The file is kept as it was, with its
`-wal` and `-shm`, also when it cannot be read; `store restore` then says "not checked". A store that `drgnx store apply`
or the update makes again is kept there too. No update and no later command removes these files: delete them yourself
when you do not need them.

`store reset`, `store restore` and `store apply` hold the hub's lock for the whole change: they refuse while a hub runs
(`drgnx stop` first), and no hub starts until they end. `store reset` and `store restore` ask once, on a terminal; off a
terminal they need `--yes`. `store apply` does not ask.

## A damaged row in `jobs.db`

One row that cannot be read does not stop the hub or the runners. The hub leaves the row in the file, goes on with a safe
value, and says it once at each start in its log, with the table and the key: a runner whose health is lost is checked again
before it gets a job, an allow-list that is lost allows nothing until you set it again ([Jobs](jobs.md)), and a pinned
artifact stays pinned.

Two numbers are the exception, the `epoch` and the version of the store. When one of them cannot be read, the hub starts and
its runners stay down. Each command for them says the reason and the way back: `drgnx store restore jobs.db FILE`, with
your last backup from the folder above or with the older copy that an update keeps of a store that it changed (`jobs.db`
or `stores/jobs.N/jobs.db` in the hub's state folder).

## `jobs.db` missing at a start

When `jobs.db` is not there at a start of the hub, and a hub ran on this machine before, the hub makes an empty one and its
runners work. The jobs, the pass records and the allow-lists of the old file are not in it. The hub says so once in its log,
and `drgnx status` shows it until the hub ends. To get the old file back: `drgnx stop`, `drgnx store restore
jobs.db FILE` with your last backup, then `drgnx ensure`. The first start on a machine says nothing.

## `jobs.db` moved or replaced while the hub runs

Do not move or replace a store file while the hub runs. If it occurs with `jobs.db`, the hub sees it at its next write to
the file. It then writes nothing more, does not touch the file that is at the path now, and makes no new one. The hub goes
on, and its runners stay down: each command for them, and `drgnx status`, says the reason. A job result that was not
saved is not lost: its runner keeps it and sends it again after the restart.

- **You moved the file:** put the moved file back at its path, then `drgnx stop` and `drgnx ensure`. Take the moved
  file and not an older copy, because the hub's writes between the move and the stop of the runners are in the moved file.
- **The file is lost:** `drgnx stop`, `drgnx store restore jobs.db FILE` with your last backup, then
  `drgnx ensure`. Another file at that path is backed up first. If a client started the hub again in between,
  `store restore` refuses and changes nothing: stop the hub and give the command again.

Use `store restore` for each file that is not the moved one, never a plain copy: the old `jobs.db-wal` can still be at the
path, and beside another file it damages that file. `store restore` removes it first.
