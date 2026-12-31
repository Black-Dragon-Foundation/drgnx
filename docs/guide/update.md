# Installing and updating

One command installs a new build of the hub and moves its stores to it: `drgnx update`. It keeps the build that
ran before, with its stores as they were, so `drgnx update --back` returns to it.

## Text history

The update that gives each project its own text history starts that history new. For work from before it, drgnx no longer
says who wrote a line and cannot undo a single change, but "revert to here" still works, from the checkpoints.

drgnx cannot tell which files an agent's shell command changed and which you changed while it ran. For such files, and
for every file that the agent's edit tool did not name, keep mine and the revert of a single change show both texts and
ask you. Your text stays until you answer.

## The undo of an agent's work

The undo of a step, a turn or all work of an agent is in the editor: see [review and undo an agent's
work](review.md). The older commands "revert to here", the revert of a single change, redo and taking a change across
branches stay switched off: they are refused with that reason, and your files stay as they are.

## A save that is refused

drgnx replaces a file only when it holds the text that drgnx last read. When another program changed or removed the
file, the save is refused and says so. Your text stays in the window, and drgnx keeps it over a restart. A file of
an agent's commit is refused the same way: read the file again, then make the change again.

## The install

Everything is in your data folder:

- `versions/COMMIT-BUILD/`: one folder per build. It holds `bin/drgnx`, the runners' `bundle/` and a
  `manifest.json` (the commit, the protocol numbers and a checksum of each file).
- `current` and `previous`: links to two of those folders. An update changes them with one rename each.
- `bin/NAME`: the stable path of each command the build ships (`drgnx`, and `drgnx-editor` when the build holds the
  editor; the list comes from the build's manifest). Each leads through `current`, so a swap changes what it starts.
- `install.json`: the state file: the current version, the version before, and the folder of each store that each of
  them uses. The update is its one writer; `current` and `previous` are made from it.
- `stores/NAME.N/`: the folders of the stores that an update changed (under the data folder, or `<state>/hub/`).
- `update.lock`: held while an update runs.
- `update.gate`: held exclusive by an update and shared by each hub start, so no start falls in an update's window.

### Your commands

Every update, and `update --back`, makes sure each command is in your user command folder (`$XDG_BIN_HOME`, else
`~/.local/bin`) as a link to its `bin/NAME`: `~/.local/bin/drgnx -> <data>/bin/drgnx`. The link names the stable
path, not a version, so a later update or `--back` changes what it runs and the link stays.

- A link that is already ours stays as it is.
- A file or a link that is not ours is never changed. The update names it, counts a warning, and prints the one command
  that would replace it, for example `ln -sfn <data>/bin/drgnx ~/.local/bin/drgnx`. Run it only if you want
  drgnx's command there.
- When the folder is not in your `PATH`, the update and `drgnx doctor` say so and print the line to add, for example
  `export PATH="$HOME/.local/bin:$PATH"` (with your real folder). They never edit a shell profile. `doctor --json` has
  these facts in `commands` (`links`, `on_path`, `warnings`).

## One command: `drgnx`

`drgnx` is the one command you type. It was two programs before: the hub's commands were `ratatoskr`, and `drgnx`
was the editor.

- A command word (`drgnx jobs`, `drgnx update`) runs that command. `drgnx --help` and `drgnx --version` print the
  usage and the version.
- No argument, a path or another option opens the editor (`drgnx-editor`, beside `drgnx`), and `drgnx` returns when the
  window is open ([projects and files](projects.md)). A build that ships no editor says `drgnx: this build has no editor`. To open a file with the name of a command, give it as a path:
  `drgnx ./search`.
- **The first install of this build** is different. The installed old program asks the new build for a program with
  the old name, `ratatoskr`. It finds none, stops and changes nothing. Run the new program one time:
  `BUILD/bin/drgnx update --from BUILD --runners later`, then `drgnx runner upgrade NAME` for each runner. Later
  builds install with `drgnx update`.
- The update removes its own `ratatoskr` links and makes the `drgnx` ones. A `ratatoskr` file of yours in the
  command folder stays, and the update names it. In your own agent files it changes only the program path of the
  entries that drgnx wrote, and prints each change. Project files are not searched: `drgnx doctor` names an entry
  whose program is missing.
- `drgnx update --back` brings back the old names, links and entries. Its last lines give the command that goes
  forward again.
## Look first: `drgnx store plan`

`drgnx store plan` (`--json` for a machine) lists what the new build would do to each store file: make it, keep it,
migrate it by N steps, rebuild it, or refuse it because the file is newer than the build. It also gives the space the
backups need. It writes nothing. A plan whose backups do not fit exits with 5. A row that would lose data starts with
`WARNING`.

## Update

```
drgnx update [--commit C | --from DIR] [--force] [--accept-loss] [--wait MIN] [--stop-unread] [--runners now|later] [--json]
```

The steps, in order:

1. Take the lock. A second update exits with 3 and names the first one's process. While the lock is held, the update
   owns the hub's start and stop: every other `drgnx ensure` (a `jobs check`, the MCP bridge, any command that
   starts the hub) waits for the update to end, up to its own `--timeout`, and then uses the hub the update started. It
   never starts one under the update. If the update does not end in time, `ensure` exits 1 and names the update's pid.
   The update also takes `update.gate` exclusive, and each `ensure` that may start a hub holds it shared from its first
   look until it returns. So the update first waits for the starts already under way, and none begins while it runs:
   an `ensure` that looked before the update began can no longer start the old build after the update's stop. After its
   start the update checks that the hub that answers is the staged build; another one rolls the update back.
   Both files are in your data folder, which must be yours alone (mode 700). The update and `ensure` correct its mode
   when others can read it, and print one line. The folders above it keep theirs. A lock that cannot be read ends
   `ensure` at once with exit 1 and the reason: it starts no hub beside an update that may run.
   The update also asks each source and live store who holds it (`FILE.writer`). When this shell reaches no hub but a
   program holds a store, the update changes nothing, exits 3 and names the file and the process. It is a hub that was
   started with another `XDG_RUNTIME_DIR`, or a process that a hub left. After the update has stopped the hub, it asks
   again and waits 60 s at most: then it ends with exit 1, no store is changed, and the hub that it stopped starts again. A
   `FILE.writer` that a dead program left stops nothing. A roll back that finds a store held after 60 s changes no version
   and no store, and the hub stays stopped. End the process that the text names (`kill PID`). Then `drgnx update --back`
   puts the stores back and starts the old version, or `drgnx ensure` starts the new one, which did not pass its check. An
   `update` to the version that is current and did not pass says the same and exits 1.
2. Choose the commit. The default is the one your tree is on. You may type it short (`--commit c1ce9b465`) or in full:
   the build's manifest holds the full id, the update compares it with what the hub says, and refuses (exit 2) a
   build that is of another commit than the one you typed. A commit with no green record is refused (exit 2)
   unless you pass `--force`, which prints a warning. The running hub is asked `jobs green COMMIT`. A hub older than
   this build cannot freeze a commit: it answers for a worktree only. Then the update asks again with the folder it
   runs in, when that folder is a git worktree whose HEAD is the commit and which has no change. Otherwise it stops
   (exit 2) and says to run the update in such a worktree, or to pass `--force`. A hub of this build answers by commit.
3. Build it and put it in `versions/`, or take `--from DIR`, a folder made by `xtask/runner-bundle.sh --install`.
   The build is the `install-bundle` stage of the project file, run on the runners as
   `drgnx jobs check WORKTREE tag=install-<12 hex of C> --out STATE/build/C install-bundle=ARCH,ARCH`, in the clean
   worktree that holds C (the same one step 2 asks about). It makes the hub and the runner bundle only for the targets in
   use: the architecture of the hub's own machine, and of each Linux runner the hub keeps (`runner list`: `arm64` is
   `aarch64`; a Mac runner needs no Linux bundle), each once. With no runner of another architecture, only the hub's own
   is built. The manifest is in the same folder; the update waits on the hub's events, and its log is in
   `STATE/build/C/install-bundle/`. A build that did not pass stops the update before anything changes (exit 2).
   The files are checked against the manifest. A relative `DIR` is read from the folder you run the command in.

   The stage reuses its release folder (`outputs-share = "release"`) and the compiler cache, so a build of a commit near
   one that was built before compiles only what changed. This works because the commit and the build id are not compiled
   into the binary: the build writes them into the copy it ships (`drgnx version --stamp SRC --out DST --commit C
   --build-id N`), before the manifest's sha256s and before any signing step, so a signature covers them. The command
   refuses (exit 1, nothing written) unless the file holds the stamp's marker exactly once and every value fits its
   field. A binary that nobody stamped (a development build) says commit `unknown` and keeps its own compile-time build
   id. A cold or cleaned release folder is only slower: cargo builds what the folder lacks.

   Before a build from `--commit`, the update reads the commit's `.drgnx/jobs.toml` with the installed hub's own pack
   rules, in the clean worktree that holds the commit. A pack that the installed hub refuses (keys of another version,
   a newer one or an older one) stops the update at once (exit 2), with the refusals, and nothing is built.

   **The install contract.** A release builds the next release: the `install-bundle` stage, and every stage, artifact,
   toolchain and cache it reaches, may use only the pack features that the previous release knows. The repository keeps
   the previous release's schema in `test/jobs/install-contract.json` (the keys of each table, the row parsers, the
   built-in presets, the placeholders and the newest format, as `drgnx jobs pack schema` prints them). A test
   (`vordr::contract`) reads the pack against that file, so a change that the installed hub could not build is red in
   the gate, never at install time. A new pack feature reaches the install stage one release after it ships. Before the
   first tag, "the previous release" is the installed hub: after each install, write the file again with the installed
   hub's `drgnx jobs pack schema > test/jobs/install-contract.json`, and commit it.

   **When the installed hub cannot build or judge the commit** (its pack is refused, or its runner system does not
   answer), the refusal says how to go on without it. On a machine that can build, in a clean worktree at the commit,
   run `bash xtask/runner-bundle.sh --install DIR`. Then run `drgnx update --from DIR --force --runners later`. Add
   `--stop-unread` when the hub cannot say what is busy (step 5).
   `--from` needs neither the pack nor the runners of the installed hub. `--force` stands for the green record that it
   cannot give, and for nothing else: step 5 still waits until the hub is idle. `--runners later` leaves the runners; run `drgnx runner upgrade NAME` for each one when the
   new hub's runner system answers.
4. Plan the stores, as `store plan` does. The plan shows a loss of data as a warning. Without `--accept-loss` (or a
   yes at the terminal) the update stops with 2 and changes nothing.
5. Wait until the hub is idle, up to `--wait` (30 minutes): no session is in a turn, and no job runs that a restart
   would cut short. That is a job of the hub's own job layer on this machine (a session's, a sealed or keyed one, a
   server), and a job on a runner whose user does not linger (its jobs end with the link). **A job that waits in the
   queue, and a job that runs on a runner that lingers, are not waited for.** A gate or a build that you started with
   `jobs check` keeps running on its runner while the hub restarts: the new hub links to the runner again, takes the
   attempt back, and a build that ended while the hub was down is committed once. A job that waited in the queue is
   still queued, and `jobs why` says "the jobs service restarted" until the next placement reads the machines again. A runner's
   own health canary is no work of anyone's. The update waits on the hub's events (the change bus of the job store, and the hub's session
   events): it reads `status` once, and again after each event, and never on a tick. `--wait` is its one deadline. If
   something is still busy at the deadline, the update exits with 4 and names it (`job:ID` for a job). A hub that runs
   and does not say what is busy (its `status` gives an error or no answer, or it cannot read its jobs) is not taken as
   idle, because jobs can be running. It is asked again until the deadline; then the update exits with 4 and gives the
   reason. With `--stop-unread` it then goes on with a warning: jobs that run can be cut. Use it for a broken hub that
   you must replace. It never cuts a job that the hub names, and `--force` does not include it. A hub of an older build says what is busy too. When no hub runs, there is nothing to wait for. Until here the
   install is as it was.
6. Stop the hub, and wait for its lock on the stores. A hub runs when its lock is held, whatever its `status` says: a
   hub of an older build, whose `status` this build cannot read, is stopped too.
7. Copy each source and live store that changes into a new folder, `stores/NAME.N/`, and let the new build move the copy
   forward there. The folder that the running version uses does not change. A copy that fails, or a store that the new
   build refuses, removes the new folders and starts the old hub again. A store that the new build must make again, with
   a loss of data, is also copied first to `<data>/backup/replaced/`, and the update says where.
8. Write the state file: the new version is current and not yet checked, the old one is the version before. Then make
   `current` and `previous` from it. An install made before `versions/` has a plain file in `bin/` with the command's
   old name, `ratatoskr`, and a `bundle/` folder beside it. The first update copies them to `versions/` as the old build
   (named by what the old binary says it is, or `flat`), so `--back` works. Your own `*.bak-*` copies are not part of
   that version, and no update removes them.
9. Start the hub from the new build and check that it runs this commit and opened every store. A new hub binds its
   socket before it serves, so the check asks for the hub's `status` again until it answers, for up to 60 seconds. If it
   never answers, the update says why the last try failed (for example, that the hub's challenge did not come). The hub
   logs each phase of its start as `start: WHAT` with the time it took, in `<state>/hub/log`. A program that the state
   file does not name as current does not serve the stores.
10. If the check fails, the update rolls back (exit 6): the old build is current again with its own folders, and the hub
    starts from it. Writes made to the changed stores after the copy are lost in the old version, and the update says
    which. The allow-lists that the command read when it started, or those of now, are carried over, as at `--back`. When
    the jobs store cannot be read at all, the roll back still goes on, and each allow-list is empty (`drgnx jobs allow`
    sets one again). The new folders stay until the next checked update.
11. Upgrade the runners one at a time (`--runners now`, the default). A runner that fails is named: it takes no jobs
    until `drgnx runner upgrade NAME` works. After the copy, the update waits for the runner's health check (the
    canary) on the hub's event `runners/health-ended` (no polling) and says its verdict: "canary passed", or a warning with the reason. With `--runners later` the update
    names the runners it left (`runners not upgraded: …`); each gets the bundle at its next link, when it holds no
    attempt, or at `drgnx runner upgrade NAME`.
12. Ask about your agent kits. For each agent CLI whose user files hold drgnx's server (`drgnx agents setup
    --user`), the update runs the new build's `agents setup --kind K --user --check`. A kit that the new build would
    write differently is told with the changes and the command that writes them (`drgnx agents setup --kind K
    --user`); **the update writes nothing** in your agent files: they are yours, and you may have taken drgnx's server
    or hooks out on purpose (then the kit is not set up, and nothing is asked). A kit that differs is no warning; a check
    that does not answer is one.
13. Clean up (below) and report. A warning count shows at the end.

## What an update never assumes

- **No machine, host or user is named in the update or the install.** The runners are what `drgnx runner list`
  says: any number, any names, none at all. With no runner, steps 3 and 11 ask nothing of a runner (the build is for
  the hub's own architecture). A machine with its jobs off (a laptop) is a normal case, not an error. Nothing waits for
  one particular machine.
- **One start path.** Every start of the hub, by any command, runs the install's stable path (`bin/drgnx`), never
  the version folder of the binary that asked. A client that began before an update, and still runs an old build, starts
  the current one.
- **One owner while an update runs.** See step 1: the update lock and its gate are what `ensure` waits on; the update
  keeps no other flag.

## Jobs on battery after this update

Jobs now run on battery by default, on this machine and on each runner. Before, a `shared` machine waited for mains
power. Who wants the pause switches it on once after the update: `drgnx runner switch --battery-ok off` for this
machine, `drgnx runner profile NAME --battery-ok off` for a runner. The old setting does not move: its "off" was the
default, so it does not say what you chose. After `update --back`, the older hub reads its old setting again: this
machine runs jobs on battery if you had allowed that, there or since the update with `--battery-ok on`; else it pauses.

## The search index on battery after this update

The search index now also fills on battery, on the fast GPU (`search.battery-engine` is on and `search.battery-gpu` is
`dgpu`). A value that you set stays. To hold it until mains power again, set `search.battery-engine` to `false`
([Search](search.md)).

## Your agents after an update

An agent CLI starts its MCP servers once and keeps them. After step 6 the hub of the new build runs, and the servers
of your agent are still the old binary. This does not break them: `drgnx` (`drgnx mcp-bridge`) passes every line to
the hub, and the hub runs the tools, so the old process decodes no answer of the new hub. They connect again when the hub is back (a call that comes while the hub
is away waits, then answers "drgnx hub restarting; retry"). You do not run `/mcp` and you do not restart the agent.
When the new build writes its kit differently (new skills, other hook entries), step 12 tells you and names the
command; your files change only when you run it.

## runtime.db step 9

The first update after step 9 deletes the old eviction events, the repeats of refused evictions and the inputs of ended
jobs from `runtime.db`, and then compacts the file while the hub is stopped. The file shrinks (about 2.2 GB to about
0.5 GB on the laptop of the one who found the problem), and the hub no longer reads those rows at its start.

## The editor

A build may hold the editor too: `bin/drgnx-editor`, and its icons in `share/icons/hicolor/NxN/apps/drgnx.png` (16 to
1024 px). The manifest lists them like every other file, so `drgnx version --manifest` hashes them. A build with no
`bin/drgnx-editor` is a hub-only build: `xtask/runner-bundle.sh --install DIR --no-editor` makes one, and the checks below
do nothing for it. `version --manifest DIR` takes a relative `DIR`
from the folder you run the command in, as `update --from DIR` does.

- After the hub's own check, the update runs `drgnx-editor --self-check` of the new version (15 s at most). It needs no
  window and no hub. It finds a face for each text role and reads a built-in theme. It exits 0, or exits 1 and says in
  one line which part failed. A failure rolls the update back as a hub failure does (exit 6), and the line is in the
  message.
- A failure rolls back only when the editor of the version before works on this machine: then the new build is at fault.
  Where no editor worked before, you lose none and the hub is good. The update stays, with a warning, and `drgnx doctor`
  says it until the editor works. This is so on a first install, and on a machine without what the editor needs from the
  system: fontconfig, FreeType, xkbcommon and the Wayland client library, not too old, and a font (every Fedora desktop has
  them). An editor that does not answer in time counts as not known, never as one that works. `doctor` says that in a plain
  line, not a warning, and it writes nothing (`doctor --json`: `editor`).
- The program that is installed judges the update. One from before this rule rolls back on a machine without a library.
  There, run the new program one time: `DIR/bin/drgnx update --from DIR` (DIR is the build).
- A machine that is only a runner gets no editor: the runner bundle has none.
- Then the update writes the desktop entry (`<XDG data>/applications/drgnx.desktop`, which starts
  `current/bin/drgnx-editor` with one file) and the icons (`<XDG data>/icons/hicolor/`), each only when it differs. The
  update keeps a record of what it wrote (`<data>/editor-files.json`). A file that is not in the record, or that you
  changed, is yours: the update names it once, with a warning, and does not change it. To have drgnx's file there, remove yours and
  run the update again. An update or `--back` to a hub-only build removes the files of the record, and the command's link.
- The update writes how it ended to `<data>/last-update.toml` (`schema = 1`; the update is the one writer). At start,
  the editor reads it and says one notice for an update that was rolled back: the version and the step.
- When the hub says another version than the editor's own, the editor says one notice that asks you to restart it. It never
  restarts by itself, and it looks at the version only when the hub link becomes ready.

## Going back: `drgnx update --back`

`--back` serves the version before again, with its own store folders. It copies and restores nothing: the older folders
were not touched by the update. The editor of the version before shows the windows and tabs as they were at the
update; what you opened or closed since then is not in them. Before it asks, it says for each store that the update changed when its copy was made and
that all writes to it since then are lost in the older version. It also names each kind of older permission or setting
that comes back: the grants of the work graph, plugin approvals, consents and budgets, and search consents. It says that
texts which you removed since then are there again, and where the newer folders are. It needs `--accept-loss` when no
terminal is there and a store changed.

The allow-lists are the exception: the lists of now replace the older ones, so your consent to a pull, a tool, a host or
a network entry stays, and a list that you removed stays removed. A list that cannot be read allows nothing, and the
last lines of `--back` name it. When the jobs store of now is missing or cannot be read, `--back` refuses and changes
nothing: it would bring back the older permissions of the runners. The jobs store gets a new epoch and each store that
comes back a new instance, so that no runner and no open view takes the older content for the newer one.

When the edit history grew since the update, the older version keeps the newer `streams` folder, so no work is lost. It
does so only when the newer folder holds each older part of the history in full. A version from before the store folders
reads each store only at its first place; `--back` to it says which history it reads and where the newer one stays.

`--back` stops the hub first and then takes its lock. When something still holds the lock after 60 s, `--back` ends there
with exit code 1. No file and no version has changed, but the hub is stopped: `drgnx ensure` starts it again when the
lock is free.

A second `--back` in a row is refused: there is no previous version to go back to. The refusal gives the command that
installs the newer version again (`drgnx update --from <data>/versions/ID`). After an automatic roll back, `--back` is
refused in the same way.

When an older program made the last update, there is no record of the store folders: `--back` only turns the links when
no store layout differs, and else names the command of that older program that puts its copies back.

A stop (a crash, a loss of power) between two steps of an update or of a way back leaves a state that the next command
finishes: run the same command again. A folder that the stopped command made and did not record stays, and each later
update names it. Remove it yourself when you do not need it.

## The record of the store folders

`<data>/install.json` says which folder each version uses. When that file is not there and a store is in a numbered
folder, drgnx cannot know which folder is current. Then no store is opened, nothing is deleted, and the message lists
each numbered folder with the first place of its store. Put `install.json` back from a backup of your data folder. With
no backup, do these steps:

1. For each store in the list, choose what to keep: one of its folders, or what is at its first place. After
   `drgnx update --back`, what is at the first place can be the store to keep; for such a store, leave out steps 2
   and 3. `ls -l` shows when each file was last changed.
2. Move away what is at the first place of that store, and keep it: `NAME.db` with `NAME.db-wal` and `NAME.db-shm`;
   for the streams, everything in that folder but `journals` and `worktrees`. An old `-wal` beside a new file damages
   it, and a streams database beside another log deletes parts of the log.
3. Move the files of the chosen folder to the first place.
4. Move each `stores` folder to another place, and start again.

When `install.json` is there and cannot be read, move it to another place and do the same.

When `install.json` was put back from an older backup, a numbered folder that it does not name can be there.
`drgnx doctor`, `drgnx status` and each update name such a folder; nothing reads or removes it.

## What is kept

After the next checked update, drgnx removes only the folders that the record lists as left and that no version of it
needs, with the old store files at their first places and the backup sets of older programs. It keeps a folder that was
written to since it was left, or that a program has open, and says so. When the database at a first place is gone, the
files beside it are removed only if they are no more and no newer than what was left there; so a database that you
moved away by hand keeps its `-wal`, and the streams their logs and `seal.key`. A numbered folder that the record does not list is
named and stays. A store that drgnx makes again is kept in `<data>/backup/replaced/`, which no clean-up touches. A
version folder is removed when the record names it no more and neither `current` nor `previous` does. The first run also
removes the debris the old updater left (`pre-*` and `aside-*` folders, and old search and work databases). It lists each
path first, and does it once. The clean step removes only what an update made or left: your own `*.bak-*` copies of the
binary and the bundle stay.

## A hub of another build

A hub whose bundle folder holds another commit or runner protocol than its own copies no files to a runner. It logs
an error, and `drgnx runner list` shows "run drgnx update". A runner that speaks another runner protocol stays
linked and takes no job: its row reads `old protocol N (hub M): drgnx runner upgrade NAME`.
