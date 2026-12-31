# Records (saga)

`crates/hub/saga` reads the record formats of a project's planning folder and writes them back unchanged. It is
pure: strings in, models out, no files and no store.

## Folders that hold only records

`agents.record-folders` (a setting of a project) names folders where no agent writes an md file. The rule has one
owner, `stjorn::records::only::refusal`: it takes the file's real path (links followed), the git top of its folder,
that project's setting, and the `edit-records` grants of the agent's ids (`norn::grants::may_edit_records`). Who asks
it:

- the agent hook, with the wire method `records/write-refusal` (`pre-edit`, the files that a `pre-bash` command
  writes by a redirect, `tee`, `sed -i`, `cp`, `mv`, `install`, `ln` or `dd`, and after the command the files it left);
- `change` (`edit`, `patch`, `replace`) and `tx commit` of an agent (`laekr::overlay::door::records`);
- a hub-run agent's own edit tool (`einherjar`).

The user's editor, the user's `change/*` methods and the hub's writes of mirrors never ask. A hub that cannot answer
refuses nothing.

**What a command left** (`kvedja::agents_kit::strays`). `pre-bash` keeps each md file of the record folders, with its
time and length, in the hook's state (one writer: the session's hook). `post-bash` compares: a file that is new for the
session, or changed while the command ran, is asked about, unless it is a live mirror, or git tracks it, it is not
changed and no commit made during the command holds it. `stop` tells once more what is still there, and after a
command with `run_in_background` also each new file, since such a command writes at any time. With no background
command, what appears between two commands is taken as someone else's (the user's editor). Limits: a background
command's change of an existing file is not seen; only the repositories of the command's folder and of the agent's
project are looked at; a rebase during a command can report files that it wrote again.

## The project of a record

An agent reads the records of its own project and of the projects a grant names (`norn::scope`), so a record without a
project is one that no agent sees. Where it comes from:

- A file's pieces are of the project of the checkout that holds the file (the importer, a tool's write, a mirror's
  edit). Rulings and moves are of their plan's project; a run is of its worktree's.
- `outside/bind` of a repository under a registered project folder makes a read grant for that folder
  (`norn::project::around`, the folder's main checkout). Nothing is read the other way, or across sister
  repositories.
- A writer says the home of a new entity (`urdr::graph::entity::Home`): a project (`Home::project`), the hub
  (`Home::HUB`: `entity.hub`, a record of no one project), or what a fact gives (`like` another record, `named` by a
  scope). There is no default and no conversion from `Option`. Only a fact gives an unplaced record.
- Only a search for a project calls `Home::found`, which takes the `Option` and what was searched, and logs a search
  that found none. The scanner holds the list (`standards.toml`, `[[one_caller]]`): `Home::named` (a scope's name),
  `norn::project::home_at` (a folder: its own project, else the one around it), `norn::project::home_of_writer` (the
  writer's project) and `norn::scope::Caller::home`. A row never has a project and `hub` together.
- work.db schema 25 marked the hub's old records and placed those that were made without a project
  (`norn::backfill`): by their scope or their research, the file they were read from, their worktree (a removed one:
  its checkout), else the one project their session wrote in. It never guesses: what stays without is counted by kind
  at each `status` call (`status.store.unplaced`). Run once by the writer's opening rule. A record made from an unplaced
  one is unplaced too, and does not follow it later.

## Plans and ledgers

- `plan::parse(text) -> PlanDoc` and `plan::render(&PlanDoc) -> String` satisfy `render(parse(t)) == t` for any text.
  Every section keeps its raw heading line and raw body; the parsed fields are views derived from them.
- A **task** starts at a heading `Task N…` at level 2 or 3 (`## Task 5: x`, `### Task 22b: y`). The number keeps its
  letter suffix (`22b`). A task runs to the next heading that is a task, has level 1 or 2, or is not deeper than the
  task; deeper headings stay in its body. Headings inside code fences are not headings.
- Sections that are not tasks go to `preamble` (before the first task), to the preceding task's `after` (between
  tasks, e.g. `# Wave B`) or to `rest` (after the last task). `waves` is the first table of a section titled `Waves…`.
- From a task body: `model` (`**Model:**`, up to ` · ` or ` (`), `files` (backtick spans of the `**Files:**`
  paragraph), `interfaces` (the `**Interfaces:**` block up to the first step or next `**Label:**`), `steps`
  (`- [ ]`/`- [x]` lines with their indented continuation lines). `body_span` is the body's byte range in the parsed text.
- `TaskDoc::set_body` replaces one task's body and re-derives its fields; rendering changes nothing else.
- `ledger::parse(text) -> LedgerDoc { header, sections }` splits at the same boundaries; a section's `task` is the
  first `Task N` its heading mentions (`## Library evaluation (Task 5 step 1)` -> `5`).

Headings and tables come from pulldown-cmark's offset iterator (`saga::md`); the text is always sliced from the source,
never regenerated, which is what keeps it byte-exact.

## DEFERRED, the build board and `board.org`

- `table` cuts GFM pipe tables out of the text line by line (`md::tables` flattens inline markup, so it is not used
  here). A table is a `|` header line, a separator line and the following `|` lines; an indented line after a row
  continues that row, so a row longer than one line is kept as written. Cells split at `|` unless written `\|`;
  cell text is trimmed but keeps its markup and escapes. Fenced code is skipped. Rows carry `raw` and a byte `span`.
- `deferred::parse(text) -> DeferredDoc { preamble, rows, rest }`: the register is the first table with four columns
  starting `#`/`id` (`| # | Area | Item | Status |`). `preamble` runs up to the separator line, `rest` is everything
  after the register's rows (other tables included). Each `DeferredRow` has `id`, `area`, `text`, `status` (raw
  cells), `span` and `raw`; `deferred::render` joins the pieces back unchanged.
- `board_md::parse(text) -> BoardDoc { blocks }`: text and table blocks in order. `tables()` lists the tables,
  `table_mut(first_header_cell)` finds one to replace its rows; prose stays untouched.
- `org::parse(text) -> OrgDoc { preamble, items }`: an item is a headline (`*`s at column 0) with `level`, `keyword`,
  `title`, `tags` and `properties` (the `:PROPERTIES:` drawer at the start of the body, after an optional planning
  line). `body` and `heading` hold the text as written, so planning lines, logbooks, source blocks and anything the
  parser does not know are kept. Keywords: the Org defaults, `NEXT STARTED WAITING HOLD REVIEW CANCELLED CANCELED`
  and any `#+TODO:` words of the preamble.

All four satisfy `render(parse(t)) == t`. A 1600-row register parses in well under 50 ms.

## Adopting and keeping in step

`drgnx graph import-records --root DIR [--only specs|plans|ledgers|decisions|deferred|build-board|board]
[--path FILE] [--dry-run]` (method `records/import`; `records/status` lists the files and their conflicted records). The importer
finds `docs/specs/**/*.md`, `docs/plans/**/*.md` (ledgers end in `.ledger.md`), `docs/decisions/**/*.md`,
`docs/adr/**/*.md`, `DEFERRED.md` and `BUILD-BOARD.md` under DIR; `board.org` only with `--only board`. A spec a
plan's `**Spec:**` line names (`.md` or `.org`, anywhere) is read too, by its plain path (`a/../b` as `b`), unless the
privacy deny-list refuses it: a file under `~/org` is read only when the user opted it in (`personal-notes-allow.json`).
Each later read of an imported file, and of the ledger beside a plan, asks the same list ([the store](store.md), "The
doors of the work graph"); while the user's deny file has a problem the import is refused and no file is read again.

- **One file.** `--path FILE` imports only that file: it must lie under DIR (compared as written and as canonical
  paths), be one the importer would find (same kinds) and not be ignored or denied; only it is backed up, imported
  and synced, and nothing is forgotten (as with `--only`). Refusals: `FILE is not under ROOT`, `FILE is not a record
  file (…)`, `FILE is ignored by .drgnx/records.toml`. `--only` takes all seven kinds.
- **The ignore list.** `archive/` is skipped by default. A root-level `.drgnx/records.toml` adds lines
  (`ignore = ["docs/specs/old/**", "!docs/specs/old/keep.md"]`) in gitignore syntax, relative to DIR: the last match
  wins, `!` re-includes, and a file under an ignored folder stays ignored (so `!archive/` imports the archive). The
  default comes first, then the file's lines. The file is at most 64 KiB; an unknown key, a non-string entry or bad
  TOML fails the import before anything is written, with an error naming the file. A file already adopted that the
  list now ignores is forgotten at the next full import, like a deleted one (its pieces are retired).
- **The limits.** After the list, a record file over 2 MiB (`MAX_RECORD_BYTES`, by its size: it is never read) and a
  file the root's git ignore rules exclude are **skipped and listed**: `records/status` answers `skipped: [{path, why:
  too-big | git-ignored}]`, what the last full import of each root left out (`meta` `records-skipped:ROOT`). The git
  rules are the root's `.gitignore` files (each folder's, read when the walk first asks about a path under it, deeper
  ones first, the last matching line of a file deciding so `!` re-includes) and `.git/info/exclude`, read through
  `gix-ignore` with no `git` process (`records::ignore::GitIgnore`). A git-ignored folder is not entered at all (the
  org folder's repositories, `.claude/worktrees/`), so its files are not listed one by one. A file already adopted
  that is now skipped is forgotten at the next full import, like a deleted one; a sync never reads or rewrites a file
  over the limit, nor one that became git-ignored (its adoption mark holds the root whose rules are asked, whether an
  import or a `records/write` adopted it; a mirror's render detaches it, "Records and their mirrors"). `--path` on a
  skipped file is refused (`FILE is over 2 MiB` / `FILE is git-ignored`). An import compares a piece's data as the
  merge patch it would write: keys other writers keep on a piece (a ledger's marks) make no change.
- **Not for this project.** `records/forget-root {root}` (the user only; `drgnx graph forget-root ROOT`) retires
  every record of a file under ROOT, with the links and rulings those files made and their mirror rows
  (detached, `forgot`), and turns ROOT's `records.adopt` off. It answers `{pieces, files}`. No file is read, written or touched:
  their bytes and times stay as they were. While `records.adopt` is off, an import of ROOT or of a folder inside it is
  refused (`not-allowed`); `records/import {root, adopt: true}` (`import-records --adopt`) turns it on again and adopts
  the root afresh (a new backup, a new notice). An import of a folder above a forgotten one adopts nothing under the
  forgotten folder (and lists nothing of it as skipped). `records.adopt` is a hub setting
  (`hattr`, [settings.md](settings.md)): `records/forget-root` writes `records.adopt = false` to ROOT's project-local
  file (`<config>/projects/<id>/settings.toml`, `<id>` from the root's path, so a folder that is gone keeps its
  setting), whose comment `# root = "…"` (written when the file is made) is how a folder above is told from one below; a repository's own
  `.drgnx/settings.toml` may set it too (a served project's value counts as well). No `meta` row any more: an earlier
  store's `setting:records-adopt:ROOT` rows move into those files at the hub's first start.

- **Forgetting moved files.** `drgnx graph forget --root DIR [--missing] [--path FILE]... [--dry-run] [--yes]` retires
  what the scan-era (parsed) sources under DIR still hold when their files are gone: `--missing` takes every source whose
  file no longer exists, `--path` names one (even a present one; a path the store holds nothing of is reported). It lists
  the sources (a dry run stops there), asks unless `--yes` (without a terminal it needs `--yes`), then calls
  `graph/put-parsed {gone}`, 1000 sources a call: the plan, its tasks and steps are retired with their history, a file
  that is still there is untouched, and a file that comes back is read again by the scan. The listing is the files the
  store recorded and the sources of live entities under DIR (`graph/sql`).

- **Backup first.** Before anything is imported, every file is copied to `<state>/hub/records-backup/<date>/` (a
  second import on the same day gets `<date>-2`, never overwriting); a file outside DIR (a spec a plan names elsewhere)
  goes under `outside/<its absolute path>`. Every target is checked before the first copy: one outside the backup
  folder, or equal to its source (by its text or through links), stops the import with an error and nothing is written.
  The first adoption of a file also copies the graph store there (`work.db`, `vacuum into`). A dry run reads and counts
  and writes nothing.
- **The notice.** A file's first import sends `records-notice {root, files, backup}` (the editor shows it once). An
  import writes no byte: an imported file is never written by the hub.
- **Pieces.** `saga::import::ops(doc, source)` turns a file into ordered pieces; each piece is one entity
  (`Origin::Imported`, `source = records:<hash of the path>`) whose `body` is the piece's raw text: a plan is its head
  (`plan`), one `task` per task (heading, body and the sections after it) and its tail; a ledger a head and one
  `note` per section; DEFERRED prose pieces (a head first) and one `todo` per row of every four-cell register table (`#`/`id` first, `status`/`state` last) and per `### <ID> — title` entry (role `entry`, status the first word of its `- **Status:**` bullet); the board a `note` per text or table block;
  `board.org` a head and one `task` per headline; a spec (`docs/specs/**`) or a decision record (`docs/decisions/**`,
  `docs/adr/**`) is a head (`spec` or `decision`, key `head`: the title, the status line and the text before the first
  level-2 heading outside code fences) and one `note` piece per `## ` section (key `section <slug>`, a repeated slug
  ` #2`; deeper headings stay in their section; `saga::spec`: title from the first `# ` heading, status from a
  `**Status:**` line or MADR front matter, `approved`/`accepted` read as `done`, headings kept as anchors; a head's
  graph status reaches its status line at the next sync: `done` is `approved` or `accepted`, `dropped` `superseded`,
  anything else `proposed`; a head with no status line is left alone). Each piece has a **key**, what it is in its file and unique there (`head`, `rest`, `row 12`, `entry
  R6-KI-3`, `task 5`, `section Done`; a repeated key gets ` #2`), and its id is `<kind>:rec-<hash of the path>-<hash
  of the key>`: importing twice changes nothing (the second report says 0 operations and adds no `tx` row), a row
  added in the middle leaves every other piece's id alone, and pieces that disappeared from the file are retired.
- **Links.** `saga::links::links(text, file, root, known)` reads a record file's links to other records from its own
  text: a relative markdown link or a backtick path naming a record is `relates`; a plan's `**Spec:**` line (or its
  first link to a spec) is `derives`; `X.ledger.md` relates to `X.md`; an ADR's link on a line saying `Supersedes` is
  `supersedes`. Links inside code fences, to files that are not records, or out of the root are dropped.
- **One regime, no merge.** A file is either imported (the file is the truth: the hub reads it one way and never
  writes it) or a mirror (its records are the truth: the hub renders it, below). There is no three-way merge of the
  two. The fields only the user may set are `saga::user_only::USER_ONLY_FIELDS` (now `matrix`).
- **Views.** `saga::view::render` concatenates the pieces in `seq` order: an unchanged graph renders the imported
  file byte for byte. The hub writes no header; a file still carrying the old view header loses it at its next write.
- **Statuses.** `saga::status::normalize` maps a file's word to the graph's (`open running needs-input in-review
  blocked waiting done dropped`): a DEFERRED row's or entry's first status word (`saga::status::normalize_deferred`: `open` is open, `fixed closed done decided mitigated` are `done`, `dropped moot` `dropped`, any other word like `moved` or `kept` stays `open`; `fixed in M2` is `done`), an Org keyword (`STARTED`
  is `running`, `CANCELLED` `dropped`; a keyword of the file's own like `BLOCKED` maps by its word), a plan task by
  its **status line**, else by its ticks. The raw text stays in the piece's body.
- **The status line.** The graph's statuses are `open running needs-input in-review blocked waiting done dropped
  accepted parked superseded`: `accepted` is a spike or experiment whose result was taken (it counts as finished),
  `parked` is the user's own choice to put work off (the matrix refuses it to every agent, grant or not), `superseded`
  needs a `supersedes` link from the task that replaced it. A plan task says its status in `**Status:** <state> —
  <reason>`, the first non-blank line under its heading; the line wins over the ticks, and with no line the ticks
  decide (all steps ticked is `done`). The ticks are those of the task's own text: a task's record also holds the
  sections after it, and no box there is ticked or counted. A sync writes the graph's status into the line when a
  tick cannot say it (anything but `open`, and `done` for a task with no steps). `open` and `done` with steps go
  back to the ticks: a
  line with no reason goes. **A line with a reason is never removed**: only its word changes (`open — <reason>`,
  `done — <reason>`), and a reason that wraps onto more lines stays as written. Only a new reason replaces the old
  one, all its lines; `plans/write` then keeps the old reason as a `progress` note of the task. A word that is
  not a state is rewritten to the state it means: in an adopted mirror `in-progress — on the desktop` (a held word,
  open, since a lease is an agent's: `norn::lifecycle::task::of_file`) becomes `open — on the desktop`; no second
  copy of the word is kept. Words that begin with no state and have no dash after the first (`not started`) all
  stay, and the state goes before them (`done — not started`). A text nobody changed is rewritten to itself (`render(parse(t)) == t`). The line's
  word is read with `saga::status::adopt_status`: a status as itself, a synonym as its status (`review` is
  `in-review`, `wip` is `running`, `merged` is `done`: `normalize`'s words); any other word is an error, never `open`.
  For the walker a word that is no status stays in the file as text, the ticks decide, and `records/import` lists it
  in `warnings` (file, task, word); adoption refuses the file (below).
- **Births: a file's tasks and plan through their writers.** A plan file's head and tasks are made by the importer
  only (`records import`, a mirror's apply): `graph/put-parsed` refuses the kinds `plan` and `task` (`a task is its
  plan file's, made by records import, not the scan`; `norn::parsed::RECORDS_OWN`). A new task piece is born by
  `norn::lifecycle::task::create` (`BirthFrom::File`: born `open`, one `create` event row), and the file's word is
  then its next event (`Event::File`, one `file` event row); a plan's head is made by `norn::plan::write` (`Create`),
  its title changed by `Title`, the word its tasks give it by `Status` (the importer's). A plan has no state of its own: its status is the word its tasks give it. If a plan
  ever gets a status of its own, it gets the full set (one state type, one writer, its exits and restart story). A
  changed task piece takes the file's text first, then its status through `task::file_status`; a re-import that
  changes nothing writes nothing. The word maps by `task::of_file`: `in-review done accepted parked superseded` as
  themselves (`by` the file), `dropped` with the reason "the file says dropped", anything else `open`. A wait word
  (`waiting blocked needs-input`) in a file that is only imported is no wait (nothing bounds it there): the task is
  `open` and keeps the word in `data.records.status_word` (and the reason in `status_reason`) for the views. **At
  adoption** (the mirror's move into `clean`, `mirror::put`) a kept word becomes a real state in that transaction
  (`task::adopted`): a wait on a task or a merge is `waiting` with its bound (`until` = now + `WAIT_SECS`), a wait on
  the user is `needs-input` with its card. In an adopted mirror, an edit's wait word that names no task, merge or the
  user holds the mirror (`blocked`, nothing applied), for each of the three words. Which entity a plan file is:
  `norn::plan::by_file(path)`, the one answer (the budget chain asks it for a job proposed by a plan's path).
- **Records as fields (`saga::record`).** `parse_plan(text, path)` reads a plan into its facts: per task the number,
  title, status and reason, `depends` (the `**Depends:**` line's task numbers), `files` (the `**Files:**` paragraph's
  code spans), `estimate_days` (`**Estimate:** N days`) and steps, the body kept as text (heading, body and the
  sections after it); per wave (a level-1 or 2 `Wave …` heading) its name, its estimate (`(… N days)`) and its tasks;
  the paths each lane owns (a table with an `Owns` column); the plan's own status (done when every task is closed,
  `in-review` when every open one is in review, `running` when any moved, else `open`). `render_plan` gives the
  same bytes back while the fields are unchanged, and writes a changed status and reason into the task's status line
  (a reason always needs the line). `parse_spec` and `render_spec` do the same for a spec or decision (`approved`,
  `accepted`, `adopted`, `final` are `done`; `proposed`, `draft` `open`; `superseded`, `rejected` `dropped`). Every
  word they cannot map is a `ParseProblem` (`FILE:LINE: task N: "wibble" is no status …`), and the file is refused.
  Set it with `drgnx plan status PLAN TASK STATUS [--reason TEXT]`, or `work op=plan_write` with `status` and `reason`.
  `drgnx task status ID STATUS [--reason TEXT]` writes the reason as a note on a tracker task; for a task of an
  adopted plan it is refused, and the refusal names `plan status`.
- **Writing a task's steps (`saga::plan::rewrite_task`).** A tick changes only the box of its step: all other bytes
  stay (nested lists, wrapped lines, paragraphs and code blocks between steps). Steps are compared by their text
  (each line trimmed, nested boxes not counted); only a step whose text changed is written again, a new one goes
  after the step before it, and one that is not in the list is taken out. A box in a code block is text, never a
  step. A new `body` still replaces the task's prose paragraphs, those between steps also.
- **Task numbers.** A number is digits and letters, with more after each dot (`Task 0.1` is `0.1`). The record's key
  and id come from the part before the first dot, as they did before, so no record is made or retired; a record with
  old data takes its number from its heading. When two tasks of a plan have one number, `plan status` and
  `plans/write` refuse it and name both ids.
- **Reading an imported file: `Mirrors::sync(path)`.** One way only: it reads the file, parses it, keeps the graph's
  id for a piece the graph knows by an older id with the same text (`align`: records adopted before the ids were
  keyed) and makes the graph hold the file's text in one transaction (`structure::apply_text`: edited pieces update
  their records, new ones are created, gone ones retired, pieces take the file's order as `seq`). The file is never
  written, and its text wins. A mirror is never read this way (the walker lists it as it is).
- **When it runs.** The mirrors' task (`holl::records::watch`) runs a pass (`stjorn::records::pass`) 300 ms after
  the last write of the front's methods: every imported file is read one way; `records/status` and an import read too.
- **Resolving.** `records/resolve {id, keep: file|graph}` (the user) or the tool `conflict op=resolve` (a manager
  or worker, under the matrix's `graph.change`, only for files under its own project's root; `conflict op=read` /
  `records/conflict` show both versions) answers a held mirror's piece conflict. `file`: the file's text becomes the
  record's (its status read from it); `graph`: the record's text stays and the mirror is rendered again. An agent
  never keeps a file's change to a user-only field (`saga::user_only::USER_ONLY_FIELDS`, now `matrix`); the user may.
- **Never committed.** The hub runs no git on record files. The files stay modified in the work tree; committing them
  is the user's.

## Records and their mirrors

An **adopted** plan, spec or decision record is a mirror: its records are the source, and the hub writes the file
from them (`stjorn::records::{adopt, mirror, worker, render}`).

- **One row, one writer.** Each mirror is one `mirror` row (path, head, state, `data` the state's fields, `ver`), with
  its stored edits in `mirror_edit`, its open claims in `mirror_claim` and the copies a privacy change kept in
  `held_copy` (norn `migrate18`). The state is `stjorn::records::mirror::State`: `rendering {target, stamps, expect,
  cause}` (committed before the file is written), `clean {rendered, stamps, renders}`, `applying {edit, author}` (the
  bytes stored first), `held {why, edit}` and `detached {why: forgot | ignored | too-big | record-only}`. `mirror::put` is its only
  writer and refuses a move not in `mirror::EXITS`. The pieces' `data.records.mirror` mark is a write-through index of
  the row. Moves run one at a time, in order (the mirrors' queue).
- **A held mirror's file is never written.** It waits only on the user: `agent-wrote` (a change made under an agent's
  claim, its bytes kept), `parse` (every problem named), `piece-conflict` (a piece the file and the records both
  changed, by text digests), `looks-like-checkout` (bytes equal to an older render), `needs-confirm` (an unclaimed
  change of a field only the user may set, until the user confirms it), `read-only` (a
  decision's mirror) or `blocked` (a `**Status:** blocked — x` the task's lifecycle refuses). The user answers with
  `records/resolve`, or edits again.
- **The confirm card is the hold's view.** A `needs-confirm` hold has one open `mirror-confirm` card (`{path, edit,
  fields}`), made by the move that enters the hold (`mirror::put`, its id kept in the hold) and withdrawn (`moot`) by
  every move that leaves it: a newer edit, `forget`, a detach. Answering it (`cards/settle`, the user only; the choice
  `mine`, `record` or `discard`) is `records/resolve` with that answer, and `records/resolve` settles the card in its
  own transaction. The answer's move is broadcast as a `mirror-state`, as every move is (`stjorn::graph::serve` tells
  the front's broadcast). A restart keeps the hold and its card.
- **A git-ignored file is no mirror.** Every render but the adoption's asks the git rules of the mirror's root first: a
  file that became ignored is moved to `detached {ignored}` by that move (its pieces' marks cleared), never written.

- **Adopting, once.** `records/adopt {root, paths, dry_run?, ledgers?}` (the user; `drgnx records adopt PATH…
  [--root ORG] [--dry-run] [--ledgers]`) parses each file into records (statuses through `saga::status::adopt_status`: `review` becomes
  `in-review`, every synonym is mapped), makes each file a `clean` mirror and marks its pieces
  `data.records.mirror`. A file with a word that maps to no status is not adopted: the report names the file, the
  task, the line and the word, and the CLI exits 1. A file the personal-notes rule denies is refused unread.
  A file is left out, unchanged, with that reason when: one of its records is deleted (a deleted record is not made
  again, and the first render would drop its text); a record that the file would change or retire is newer than the file,
  or changed since the last move of its mirror; its memory is forgotten or superseded; or an earlier file of the same run
  writes one of its records. Each reason names the records. `--dry-run` runs the same transaction, the mirror's row and
  first render included, and rolls it back. Both runs list, for each file, the records created (a research's sources and
  findings too), updated and retired, and the `effects`: each change of a state, each new card and a file that is
  written again; for a ledger also its `move` records and that its notes are about the plan beside it (also a plan
  earlier in the same run). The records, their marks and links, the mirror's row and a repository that the hub learns
  from the file's folder are one transaction. The transaction takes the text that was read: a file that holds another
  text then is left out (`the file changed: run again`), and the write after it keeps a save that it displaces. When only the write of
  the file fails after it, the report says that the records and the mirror are written and the file is not. A failure in
  one file is its problem line, and the report of the other files stays.
  "Newer" compares the time of the record's last change with the file's modification time, so a file that a tool such as
  `git checkout` has just written counts as new. Therefore:
  - A file that is a mirror already is left out: its changes reach the records through the mirror, with its holds. A
    file whose text is the mirror's last render is reported as adopted, and nothing is written.
  - The row of an ended mirror keeps the digests of the texts that the hub wrote. A file that holds one of them says
    nothing new: no record changes, and the file is a mirror again (rendered from the records).
  - A file that was never a mirror takes no state from a record and no line of its title or text: a record that it
    would change so is named, and the file is left out.
  `records/write` and `plans/write` make their new files mirrors from the start. `records/mirrors` (`drgnx records
  mirrors [--json]`) lists every row: `{mirrors: [{path, entity?, state, reason?, last_render?}]}`.
- **After adoption** the walker (`records/import`, `import_core`) reads the file no more: it lists a mirror as it is.
- **Rendering.** After a change to a mirror's records it is rendered (`Rendering` committed first, the text and the
  pieces' stamps read in one snapshot). The text goes to a swap file beside the mirror, which is exchanged with it
  (`eitri::exchange`), so the bytes it displaced are never lost: bytes other than the ones the row expected are a
  save that raced the render and are seen as an edit. They stay in the swap file until the store has them. Then `clean`,
  with the last 32 render digests. The swap file has the permission bits of the file that it replaces, from its making.
  When there is no file, the swap file is renamed only to a free name (`eitri::rename_new`), so a file that the user makes
  in that moment is exchanged as any other.
- **The hidden files of a mirror** are its swap file, `.NAME.mirror-swap`, and its save files, `.NAME.mirror-save-1`, `-2`
  and so on (`norn::hidden` has the names). `mirror::hidden::Hidden` is the only code that writes, moves and removes them.
  - A text in the swap file goes only when the hub knows it: a render, what the row expected in the file, or a stored edit.
    Any other text is a save of the user, and moves to a save file first. Each render does this before it writes the swap
    file, and so do the restart, a forget and an attach.
  - The swap file of a mirror that ended (an older hub left some) moves to a save file: at the start of the hub, when the
    deny-list that keeps its file out is applied, and, after a problem of the list, when another list is in force. It goes
    without a save file only when it is byte for byte what the records render to now (a render that never got into the
    file). The row names no older render, so any other text is kept, and the notice says only that it can be a save.
  - A save file gets a name that is free (an exclusive create), so no file is replaced and the hub never writes to it
    again. A text that the file or a save file has already makes no new one. The user deletes the save files; the hub never
    does.
  - The user gets one notice (`records-save-kept`, or the notice of the deny-list) with the number of files. The log has the
    names.
  - The deny-list judges each by its file ([the store](store.md), "Paths are resolved, never trusted as text"), and they
    are no record files.
  - git sees them as untracked, unless the project ignores them.
- **Who edits a mirror.** The user, by hand; agents never (they use `work op=task_update`, `plans/write`, `records/write`).
  The mirrors' one task (`holl::records::watch`) hears the OS (`eitri::watch` on the mirrors' folders, not recursive,
  no poll; an overflow is a rescan of every mirror; when a folder's watch begins, its mirrors are looked at once,
  because the OS tells only of changes after that, and an edit saved in place while the pass after an adoption read it
  half written is otherwise never seen again) and sends each change to the worker as `FileSeen` by the agent of
  an open claim, else by nobody (`records/saved` sends the user's own saves as the user's; when the watch saw the
  write first and held it, the user's save of the same bytes is taken again as the user's). The bytes are stored
  (`mirror_edit`) before anything else; then one transaction parses them, compares each piece's text digest with its
  stamp, and applies, holds or renders:
  1. bytes equal to an older render are a checkout: held (`looks-like-checkout`), never silently reverted;
  2. a change under an agent's claim is held with its bytes (`agent-wrote`);
  3. a text that does not parse is held (`parse`), every problem named;
  4. a piece whose record changed since its stamp too is held (`piece-conflict`);
  5. an unclaimed change of a field only the user may set is held (`needs-confirm`); a refused `blocked` line is held
     (`blocked`);
  6. the rest is applied in the user's class (an unclaimed change as nobody's), the task moves go through their
     lifecycles with their notices in the same transaction, and the mirror is rendered again.
- **The restart story** (from the row alone, the file only compared with what the row names): `rendering`: the file
  equal to the target is written, equal to what was expected is written again, else seen as an edit; `applying`: the
  stored edit is applied again (applied pieces equal their records); `clean`: a file other than the render is an
  edit by nobody; `held`: kept, the file untouched, unless it changed again; `detached`: nothing but
  the move of a swap file that is left. A file that the deny-list keeps out is not touched here: `apply_privacy` does that,
  before or after the restart, with the same end. The text in the swap
  file is the edit when the file is the target; else the file has a newer text, and a save in the swap file goes to a save
  file. Every open claim ends. A restart twice is a restart once.
- **A file that the deny-list keeps out** (a new deny entry, or an opt-in taken out). Its records go, its text stays:
  `mirror::apply_privacy` ends the mirror (`detached`, `forgot`) in one turn of the mirrors' queue, and only then does
  `norn::privacy::apply` retire the records. A save that a render displaced, and that is not back in the file, goes back
  into it first: from the swap file (`rendering`, after a crash) or from its stored edit (`applying`, `held`). It goes
  back only when the file holds exactly the last render. When the user saved a newer text, that text stays, and the save goes
  to a save file beside it. So does each other stored edit that still waits (`held` or `pending`, from before the file was
  forgotten); an edit that was in the file itself as the mirror ended is `discarded` and waits no more. Then the stored
  edits of the file (`mirror_edit`) go too, also the discarded ones, and also those of a mirror that ended before. A save
  that can be written neither into the file nor beside it (a full disk, a folder with no write permission) is not lost: the
  mirror and its edits stay, the notice says that a save waits, and the next list, or the next start of the hub, tries
  again. A denied file is not made a mirror again: the pass over the decisions and the research leaves it out, and
  `records/adopt` names the reason.
- **A mirror waits while the deny-list has a problem.** Each move asks `Lane::refusal` before it reads or writes the file.
  While the user's file is broken (and not bypassed), a move does nothing: the row, the edit in the file and the changes of
  the records stay as they are, and `records/resolve` is refused with the problem in words. When another list comes in
  force (`SharedDeny::changes`, an event), the mirrors' task looks at every mirror: first its file, then its records. So
  an edit that waited is taken as any edit, and a record that the user and an agent both changed is a `piece-conflict`.
  A claim that ends in that time ends with no look at the file, and none begins, so the change is nobody's: a field that
  only the user may set still asks the user. The mirror of an opted-in file that is not there now waits in the same way,
  and works again when the file is back and the list is loaded.
- **A mirror whose records are all gone** (a revert of the transaction that made them) ends at its next render, and the
  file keeps its text. An empty file with no record is no such case.
- **Outside agents.** The hub writes the mirrors list `<hub state>/records/mirrors.json` (`{mirrors: [PATH…]}`,
  `stjorn::records::worker::write_list`) whenever the set of mirrors changes: the mirrors' task writes it after each
  pass and each change it sends (`holl::records::watch`). The harness hooks read it as it is, with no age check:
  one refuses an agent's file edit of a mirror (naming the tool to use); the other claims the mirrors a shell command
  names before it runs (`drgnx records claim PATH… --agent ID`, `records/claim {paths, agent?}`, a `mirror_claim`
  row) and releases them after it (`drgnx records release PATH… --agent ID`, `records/release`). A change seen
  while a claim is open, or at its release, is the agent's and is held with its bytes. A claim ends by its release, by
  the agent's session end (`records/release` with no paths, `drgnx records release --agent ID`: every claim it
  holds) or by a hub restart, never by time. Both answer `{mirrors: natnum}`, the mirrors among the paths. An agent
  that is killed runs no session-end hook: the hub ends the claims of its hook ids (`KIND:SESSION`, the key a claim
  keeps) when it sees the agent process end (`workbench::watch`, a `pidfd` event) and when it starts and finds the
  process gone (`workbench::restore`), as `ClaimEnd::ProcessEnded`; a change the agent made under a claim is seen as
  its own, as at a release.
- **Edit provenance.** The org's edit hook (PostToolUse on Edit, Write and Bash) reports each edit with the tool that
  made it: `drgnx records edited PATH… --tool edit|write|shell|script|formatter|generator [--agent ID] [--note
  TEXT]` (`records/edited`, user class). The hub writes an `edit` event with the tool, `touched` links from the lane
  whose worktree holds the files (and from the task it works on), and the hook's note as a `rule` note on that lane:
  the hook adds one when a shell command changed a tracked source file outside `cargo fmt`, a registered generator and
  the check scripts. Files no lane holds are in the event only.
- **Hub-run agents.** Their file writes come through the ACP client's `fs/write_text_file` (einherjar
  `Session::write_file`) or a project chat's pair door; both ask `adopt::mirror_refusal` first, and a mirror is refused
  (`-32000`) with the tools that change its records.
- **Ledgers.** A plan's `<x>.ledger.md` adopts too: its head and sections are notes (`data.kind = "ledger"`), each
  `about` the head of the plan `<x>.md`, and the mirror renders from them byte for byte. Ledgers are not adopted until
  the user turns that on: `records/adopt` refuses a `*.ledger.md` by its name, the problem naming the option, unless
  `ledgers: true` (`drgnx records adopt --ledgers`) asks for them.
- **Owned paths.** An adopted task keeps its `**Files:**` paths as `data.files`, and the plan's head keeps the lanes'
  `Owns` table as `data.owns {LANE: [paths]}` (a path ending in `/` owns the folder).
- **Moved files.** A ledger's `Moved …` bullet (and the bullets nested under it) maps files to new places:
  `` `a.rs`, `b.rs` -> `crates/x/src/` `` (a target ending in `/` takes each file's name), under the `## Wave N`
  heading it sits in (`saga::ledger::moves`). Each one is a `move` record, `move:<12 hex>`, `data {from, to, wave,
  plan, ledger}` (`stjorn::records::moves`), made at adoption; one the ledger no longer names is retired.

## Overlap, lanes and flakes

- **Overlap** (`starf::work::overlap`; the tool `work op=graph_overlap start=A end=B [path=REPO]`). A side is a plan
  (`plan:…`), a lane (`lane:…`) or a branch (`branch:NAME`, of the repository `path`). Each side touches paths
  **now** (its branch's diff against its base, `git diff --name-only BASE...BRANCH`, a branch side's base being the
  repository's `HEAD`, and a lane's uncommitted files) and in the **future** (the `files` of its plan's tasks not yet
  done, dropped, accepted, superseded or in review; a lane's only under what it owns). Every path goes through the
  `move` records first, so a file a ledger moves is compared at its new path (its use is `moved {from, to, wave}`).
  The answer is `{shared: [{path, a, b, verdict}]}` in path order, each use `{use: now|uncommitted|future|moved, …}`.
  The verdict is `trivial` for generated or append-only files (`methods.json`, `class-matrix.json`, `hub.md`,
  `Cargo.lock`, a `lib.rs` both branches change by `mod` lines only), else `conflict`.
- **Lanes** (`norn::write::lanes`, their lifecycle `norn::lifecycle::lane`): one `lane` entity per plan and lane name
  (`lane:<12 hex>`), `data {plan, name, agent, branch, worktree, base, head, uncommitted, owns, next_step, last_run,
  waits_for, state}`, its status `working | waiting | paused | idle | closed` and `data.state` the state's fields
  (`task` while working, `on` while waiting, `why` while paused or closed: merged, abandoned with a reason, or its
  worktree gone). Only the lane's agent, the user or the hub moves it; a waiting or paused lane says why (`reason`), and
  a closed one takes no more changes (name a new lane). The outside tool `lane op=write` (a bound agent; its own identity
  is the lane's agent) creates or updates one; a new lane names its branch, worktree and base, and owns what the plan's
  `Owns` table gives its name unless it says otherwise. On every git event the ref watcher refreshes each open lane's
  `head` and `uncommitted` count, and closes a lane whose worktree folder is gone; a git that cannot answer changes
  nothing. `lanes/list {plan?}` and `lane op=read {plan}` list them; `lanes/brief {lane}` and
  `lane op=read {lane}` answer the **resume brief** (`starf::work::brief`): the lane, its plan and wave, branch,
  worktree, base and head, the uncommitted count, what it owns, its current task and next step, its last run with
  the run's verdict, what it waits for, and the last notes about it. CLI: `drgnx lane list [--plan P]`,
  `drgnx lane brief LANE`.
- **Flakes** (`norn::write::flakes`, `stjorn::flakes`, their lifecycle `norn::lifecycle::flake`): one `flake` entity
  per test row (`flake:<12 hex>`), `data {test, first_run, last_run, count, state}`, status `open | owned | fixed |
  proved | wontfix` (`data.state`: the runs, the owner `who`, the fix `commit` with `since`, `by` and its proving
  `runs`, a won't-fix `why`). A run's failing test row is a flake when its lane's branch did not touch it: a
  conformance case whose file (`test/conformance/<row>.jsonl`) it did not change, or a test of a package
  (`crates/<area>/<pkg>/…`) it did not change. When git cannot say what the branch changed, no row is judged. A row a
  gate holds as flaky (failed, then passed on the same tree) is one too. `flakes/write {op: own, test, owner}`,
  `{op: fixed, test, commit}` and `{op: wontfix, test, reason}` (the user) take it on; after a fix only a passing run
  whose lane worktree has the fix commit counts, and `work.flake-proof-runs` (3) of them prove it. A fix with no
  proving run in 14 days goes back to its owner, as does a failure after the fix; a failure after it was proved opens
  it again. `flakes/list` and the outside tool `lane op=flake` list them; CLI: `drgnx flake list|own TEST OWNER|fixed
  TEST COMMIT|wontfix TEST REASON`.

## Wait points and the merge queue

- **A wait point** is a `blocks` link, in or across plans (adopted tasks link like tracker tasks): `work op=task_link
  kind=blocks src=B2 dst=A3 wait=in-review` stores `data {wait: "status", status: "in-review"}`, `wait=landed` stores
  `{wait: "landed"}`. The ready query (`norn::tracker::ready_sql`) clears a status wait when the blocker reaches that
  status or closes, and a landed wait only when a `merge` that carries the blocker is `landed`; a plain `blocks` waits
  for a close.
- **The merge queue** (`norn::write::merges`, its lifecycle `norn::lifecycle::merge`): one `merge` entity per
  repository, branch and target and generation (`merge:<12 hex>-<generation>`; the repository is the common git dir,
  so every worktree of a repository names the same one), status `queued → gating → ready → landed | refused`, `data
  {repo, branch, target, generation, tasks, waits_for, position, state}` with `data.state` the state's fields (the
  `head`; the gate `run` and `since` while gating or ready; the landed `sha` and `at`; the refusal `why`: manual with
  a reason, branch gone, target not watched, superseded, gate red with its run, or timeout). Queuing a pair again
  after it landed or was refused makes the next generation; the old one stays as it ended, and a pair has one open
  merge at a time. `ready` needs a `run` with `verdict = "pass"` on the merge's head; a new head sends a merge back to
  queued; a gating or ready merge not landed in 24 h is refused (timeout). Landing or refusing a merge tells the tasks
  that wait on it. `queue/list` answers a page of at most 256: the open merges, then closed ones, latest first, and
  `next` for the older closed ones (`drgnx queue list --cursor`); the ref watcher reads the open ones only. Doors: `queue/list`, `queue/write {op: add|order|gating|ready|refuse}` (the user; `add` names its
  `repo`, `drgnx queue list|add [--repo DIR]|order|refuse`), and the outside tools `queue op=read`, `queue op=write` (a
  bound manager; `repo` defaults to the agent's home folder). A merge into a target that is not one of
  `work.integration-branches` is refused at once (target not watched).
- **The ref watcher** (`stjorn::refs`): it follows each [open project](hub.md#open-projects) as a reader of the
  project's watcher. When the project opens, when its integration branches change and on a git event it checks each
  open merge of that repository into one of `work.integration-branches` (`git merge-base --is-ancestor HEAD TARGET`),
  lands it at the target's head, moves it to its branch's new head, or refuses it when its branch is gone or its target is no
  longer watched. A landed merge whose head left its target stays landed with one `rule` note.
  It watches the integration branches' refs themselves (`refs/heads/<branch>` in the repository's git dir, the
  watcher's `Ref` event), so a merge made in a worktree the hub does not watch lands at once too.
  A ledger's branch counts as merged once it is in one of the same branches.
  The branches are those of the repository's own project. While its settings file cannot be read, no merge is queued,
  landed or refused, and what a plan says of its branch stays as it was. When the file is right again, the waiting
  merges are judged at once.
- **The notice** (`norn::tracker::notices::wait_cleared`): when a wait clears, "B2 landed in rel/0.1.0 at SHA; A3 is
  ready" (or "B2 is now in-review; …") goes to each attached outside agent the user bound as manager and to the
  waiting task's assignee, and a `wait-cleared` note on the waiting task wakes a hub-run manager through its digest.
  It never starts an agent.

## The seam: text to structure

`holl::records::structure` is the step from a record file's text to the graph's structure, with no file I/O and
no merge. The importer and the one-way read use it for the graph side; records kept in the stream log call it on
each take of a document (and `render` to seed one).

- `pieces(db, file) -> Vec<PieceRef {id, key, kind, role, seq, version}>`: the file's live pieces, in `seq` order.
- `apply_text(db, file, text, meta) -> Applied {tx, created, updated, retired, refused}`: `saga` parses TEXT, a piece
  the graph knows by an older id keeps it (by its text), and the acts (new, changed and retired pieces, `seq`, the
  plan links) go in **one transaction as META's actor**. `tx` is none when the graph already holds the text (no `tx`
  row is added). A caller of class agent or extension never changes a field only the user may set
  (`saga::user_only::USER_ONLY_FIELDS`): a piece that would add, change or drop one is listed in `refused` with the reason
  and left as it is; the user and the hub's own writes are not screened. The file's kind is its pieces' kind, else its
  path's (`DEFERRED.md`, `*.ledger.md`, a `plans/`, `specs/`, `decisions/` or `adr/` folder).
- `render(db, file) -> String`: the pieces' texts in `seq` order. An unchanged graph renders the file byte for byte.

The first adoption of a file goes through `apply_text` as the hub. `Mirrors::sync` (an imported file) reads the
file and hands its text to `apply_text`; a mirror's render reads the pieces and writes the file. Neither merges.

## Scale

`cargo xtask measure records_org_scale [--reps N] [--out FILE]` measures the records system at the size of an org
folder. It runs ratatoskr's `records_org_scale` example (release), which generates under `target/records_org_scale/`
a project of 2,000 record files and about 50 MB (900 plans of 20 tasks, 199 ledgers, 600 specs, 300 decision records
and a 1,500-row `DEFERRED.md`), then, N times (5 by default) on a fresh store, times the cold import, the second
(idempotent) import, `sync_all` and `records/status`, and removes the tree. The medians and the process's peak RSS
are written as a `vag` report to `crates/std/vag/baselines/records_org_scale.json`. They are a baseline, not a bar:
the bars are set from them. Run it on a quiet machine: `drgnx jobs check WORKTREE measure` runs it on the runner's
timing island. The stage's log then has the cores, the island and the numbers (the job's tree is read-only, so the
baseline file stays as it is).

The first baseline (5 reps, medians, in a build container on an x86-64 desktop):

| Step | Median |
|------|--------|
| cold import | 88.4 s |
| second (idempotent) import | 28.5 s |
| `sync_all` | 29.3 s |
| `records/status` | 1.19 s |
| peak RSS | 104 MiB |

The idempotent import and `sync_all` cost a third of the cold import although nothing changes: both re-read and
re-parse every file. That is where a bar will bite first.

## The backup's life

A records backup (`<state>/hub/records-backup/<date>[-n]/`, made before an import adopts files) is a copy to return to,
not a record. The disk register counts it (`records-backup` items, with the nightly copies of `work.db`: `store.md`,
"The backups on the disk register"): it stays at least a day, goes only after 3 days, and only when the disk is below
the free-space floor or over drgnx's quota, oldest first. Nothing else removes one.

## Run records

A merge-gate check that ended and a recording that finished each become one `run` entity in `work.db`
(`records/runs.rs`). Only the hub writes one (`Class::System`; an agent, an outside agent or the user is refused with
`runs are the hub's`).

- **Gate checks.** The hub subscribes `Queue::on_check_ended` when the disk sources are added. A check with
  `role: gate` makes a run titled `check <tag or tree>: <verdict>`; an author's check (an agent's or the user's tip)
  makes none. The run keeps the verdict, the times, the tree, the commit, the artifact keys and each stage's name,
  verdict, test counts (`[ran, failed]`), duration and machine (`local` or a runner's name); not the job ids or logs.
  Two deliveries of one check's end make one run: the writer looks again before it creates.
- **Recordings.** The recordings source reads each manifest it lists: a `complete` one makes a run titled `recording
  <dir>: complete`, with the manifest's provenance, adapters and providers, its spend (`cost_usd`) and `replay`, the
  command that replays it (`DRGNX_REPLAY=<dir> drgnx serve`). An `incomplete` one makes none yet; a manifest of
  another format or a newer version is skipped and logged. When the disk register removes a recording, its run stays and
  `replay` becomes `replay_gone: true`.
- **Links.** `ran_for` goes from the run to the commit (`commit:<sha>`, when the graph has it) and to each live plan
  or task whose ledger names the check's worktree.
- **Writing twice is writing once.** The id is `run:rec-<hash of source and key>`: a check's id, a recording's
  directory name. A write of the same run with the same fields and links makes no tx; a changed field updates the run.
- **Finding them.** `work op=task_find` with `{kind: "run"}` lists them (words search their titles);
  `work op=graph_neighbors` of a commit shows the runs that ran for it.
- **Their life.** The nightly timer, after the copy of `work.db`, drops the `stages` of runs that ended more than 90
  days ago (`stages_dropped: true`); the run, its verdict and its links stay. A run that is linked (`ran_for`) to a
  task that is not closed keeps its stages.

### Evidence and gates

A test stage of a run keeps the rows of its failed tests (`name` and `verdict`: `fail` or `crash`) in its data, the
stage's `command`, its `filter` (a filtered red run) and a `test_set` (a hash of the sorted names). The run keeps the check's
`tag` (`mut:m34` tells the run of a mutation). A stage with no rows keeps none. `RunData` is the typed form of a run's
data.

The names of the tests that passed or were skipped are kept apart: each name once in `test_name`, and a row of `run_test`
for each test of a stage (`urdr::graph::passed`). A run keeps them only while a task that it is linked to is open (not
`done`, `accepted`, `dropped`, `parked` or `superseded`). They go in the transaction that ends the last such task, and in
the nightly pass for a run with no open task. After that nobody can say that a given test passed in that run; the counts
and `test_set` stay.

The process gates of a task are the hub's facts, read by `records/process_gates.rs` from the runs linked to the task, with
the pure rules in `vordr::process`. A report (`work op=report_test`) never meets a gate: with no `run` it is stored as a claim,
and a `run` that is not a run record is refused (`no such run`).

- `red`: every red row of the task's plan (its `**Tests:**`) ran and failed on an assertion in one run. A compile error
  counts only for a row marked `red: compile`.
- `green`: a later run (later tree, and later than the last fix round's start) has every red row passing and every stage
  passing. A task with no red rows takes its last passing run.
- `mutations`: the run of each mutation of the plan's table (`mut:mNN`) failed its row.

`stage_gates` on the task keeps each gate met and the run that met it. Only the hub writes a gate (`Refused::NotOwner`
for an agent). `lifecycle::stage` is the one writer of `data.stage`; `lifecycle::finding` is the one writer of a
`review_finding`. The loop tools (`work op=next`, `dispatch`, `work op=impl_report`, `work op=review_finding`, `work op=review_done`,
`work op=ruling`) record the loop and move the stage only through them: a dispatch needs a model tier and the right round
(rounds four and five go to a fresh session, one tier up); a sixth round needs a ruling; two dispatched tasks of one wave
may not own a path in common (`data.owned`, `data.wave`, set at import); a `Done` report with no green run is refused.
A `review_package` is built from the hub's runs and the test-file edits made after the red run, never from the
implementer's words.
A task with no stage, one made by hand, is at the first stage of its kind (the kind that its text says, else a feature):
`work op=next` answers it there and `work op=ruling` records on it (`lifecycle::stage::current`, which writes nothing).

## Writing specs and decisions

`records/write` (tool `work op=records_write`) and `records/read` (`work op=records`) take a spec or decision by section. A read
answers the head, every section (`key`, `id`, `heading`, `body`, `conflict`), the links and the `version` (the highest
`updated_tx` of the file's live pieces). A write is `{record?, kind, project?, path?, title?, status?, sections:
[{key?, heading, body, after?}], remove?: [key], base_version}`:

- **New record:** `path`, `title` and a project (an agent's is its own) are needed and `base_version` is 0. `path` is
  exactly `docs/specs/<repo>/<name>.md` (or `docs/decisions/…`; `docs/plans/…` for a plan) under the project root: plain
  components of letters, digits, `.`, `_`, `-`; `.md` in lower case; no link on the way, no nested `.git`, not there yet.
  The hub creates the file with `create_new` from `saga::spec::new_text`, then imports it as the caller and makes it a
  mirror in one transaction (`mirror::create`: the records, the mirror row and its pieces' mark), so a revert of that
  transaction takes them together. A failed write removes the file.
- **Existing record:** `base_version` must equal the file's current version, else `held: the record changed since
  version B (now V); read it again` and nothing is written. A section with a `key` is replaced; one without is new,
  after `after` or last; `remove` drops sections; an unknown key, a heading with a line break or a leading `#`, or a
  body holding a level-2 heading outside a fence is refused. The change is one transaction as the caller; the
  mirror is rendered after it (a hand edit not seen yet is seen first, and a section changed in both places is held).
- **Agents:** the matrix's `graph.change` is needed. An agent's record starts `proposed`; moving it to approved
  (`done`, `approved`, `accepted`) also needs `task.done`, which a worker never has. A text that sets a user-only field
  (`matrix: …`) is refused. An agent reaches the records of files under its own project root only: a piece of no
  project (an imported or `records/write` record keeps `project` null) is its project's when its `data.records.file`
  lies under that root (`effects::Scope::allows_ent`). The scope is checked before the matrix, so a record outside it
  makes no card. Every session has `work op=records` and `work op=records_write`.
- **Outside agents** (bound by the user: [coordination.md](coordination.md), "Binding an outside agent") write as
  their own `ext:…` actor. Rewriting a record whose pieces they did not all create is `graph.change` at most Ask: a
  card, and nothing is written until the user answers; they never approve one.
- **A plan's mirror:** `plans/write` takes the same `path` for a new plan (`docs/plans/<repo>/<name>.md`; an agent's new
  plan needs it), and the file is a mirror from the start. On a plan with a mirror, a task's title, body and steps
  change its piece too (the body keeps its `**Label:**` paragraphs and replaces its prose; the steps replace its
  steps), so the mirror is rendered with it, and a hand edit of another task in the file is applied first.
- **Agents and files:** an agent's file edit of a mirror is refused (the hub's own agents by `mirror_refusal`, outside
  agents by the org's hook), and a shell command's change under its claim is held. Agents write through
  `work op=records_write` and `work op=plan_write`.

## Templates and the review gate

A design spec (a file named `*-design.md`) follows the `design` template (`saga::templates`): Intent, Goals (with
non-goals and anti-goals), Constraints, Approaches, Design, State ownership and Decisions. A section matches when its
heading's slug starts with the template's word (`Goals, non-goals and anti-goals` is `goals`). State ownership names,
for each entity with a lifecycle, its one store, its single writer, its states with their reasons and exits, and what a
restart does to each state. The `plan` template (header, global
constraints, review focus, waves, tasks, mutations) is defined for plan checks; `records/write` gates specs only.

`records/write` moves such a spec to `proposed` (from any other status, a new record included) only when
- every section the template requires is there, else it is refused (`invalid-params`) naming the missing ones; and
- a live `review` record is linked to the spec's head (`review --reviews--> spec`; kind `review`, data `{of, by,
  findings, settled}`: a review panel's or a builder check's run with its findings and how each was settled), else it
  is refused (`not-allowed`).

Nothing is written when either refuses. The gate holds for every caller, the user included. A new record starts
`proposed` unless it names another status, so a new design spec is written with `status: draft` and proposed after its
review. Approval stays the user's (above). Specs with no template, and every other move, pass.

## Decisions as mirrors

Every live decision (`decision:N`, as `work op=decide` made it) is rendered as a file under the org folder:
`docs/decisions/<repo>/NNNN-<slug>.md` (`stjorn::records::render::render_decision`), where `<repo>` is the repository
under the org folder the decision's `paths` name first, else the org folder's own name. The file holds the title, the
status, kind, origin, author, task and paths, the reason, and the sources (the user's words quoted). The pass
renders them after a write, once the user adopted the org's mirrors (the org folder is the one above the mirrors'
`docs/`); with no adopted mirror nothing is rendered. Each is a read-only mirror (row kind `decision`): rendered by
the same move as every mirror, only when its bytes change, so Hrafn indexes each decision like any doc. A hand edit
of one is held with its bytes (`read-only`) and never applied: a decision changes through its tools. The walker never
imports a decision's mirror.

## Memories and research

A memory and a research (`docs/research/<repo>/<file>.md`) are records (`norn::write::memory`,
`norn::write::research`). A research file is a mirror (`stjorn::records::memories`, rendered through `saga::research`,
so a render of an unchanged record is byte-equal to its file). A research's title is its entity's title only. The title
of a memory's entity is text for the search, `NAME. DESCRIPTION`, so that full text and the vectors find a memory by its
description; a person sees `name`, and `data` (`MemoryData`) keeps `name` and `description`. **A memory has no file** (the user, 2026-12-16: the
records replace Claude's auto-memory; they are the one store, and a file in context costs tokens): no mirror, no
`MEMORY.md`, no hub write into `kb/memory/`. A mirror an older hub made of a memory file ends at the next pass
(`detached`, `record-only`); the file stays as it is, and the hub deletes none.

- **Kinds.** Entities `memory`, `recap`, `dead_end`, `entity`, `source`, `research`, `finding`; links `anchors`,
  `rests_on`, `cites`, `supports`, `contradicts`, `derived_from`, `mentions`, `found_in`, `recap_of`, `dead_end_of`.
- **One state.** `norn::lifecycle::validity` is the only writer of a memory's, source's, finding's and entity's state
  (`candidate`, `active`, `stale`, `superseded`, `invalid`; each with its typed reason; a restart changes nothing: no
  state is timed). A memory's identity is (scope, name); its id is the hash of both when it is made, and a rename keeps
  it.
- **Stale.** The event `anchor_changed` moves an active record to `stale`, which keeps the first changed anchor. A
  stale record is still recalled, its line says which anchor changed, and a list of `active` records holds it. A
  confirm or a plain write of the same memory makes it active again. A `file:` or `symbol:` anchor can end in `@HASH`
  (12 hex digits); the link's entity has no hash.
- **Who sends `anchor_changed`.** Each open project looks at the files that the `file:` anchors of the current memories
  name (`muninn`, `methods/anchors.rs`): when it opens, when its index publishes a snapshot and when a memory is
  written. There is no timer. The first look pins the content id of each file as `@HASH`; a write or a confirm takes the
  hash away, so that the next look pins the files as they are then. A later look that finds another content, or no file,
  makes the memory stale. A file that the index has not read yet, or has read as it was before the last change, gives no
  verdict. A `symbol:` anchor is not looked at. A `code` read does not open a project, and a change between a write and
  the first look is not seen.
- **Which file an anchor means.** `muninn::anchored` is the one rule, for the stale check and for the lines that a
  `code` read adds: the records' folder's own file of the path, else that of the first repository directly below it. A
  read asks it with no open project: the file in a linked worktree is that of the repository's main checkout, and the
  checkout's folder names the project that a `project:NAME` memory must have. The read looks at the records' folder only
  when an anchor's path ends the file's.
- **A relative path of a record, and the deny list.** `norn::records_folder` is the one owner of what such a path means
  below the records' folder (the folder above the `kb/` or `docs/` of a mirror that is not detached): its own file, or
  that of a repository directly below it. `muninn::anchored` takes the first file that is there; the deny list's
  judgement (`norn::kept`) takes every one, and a denied one keeps the record out. That meaning is for a record of the
  hub itself. A record of one project lies under that project's checkout, and a record with neither has no place, so it
  stays out and the answer says so. The judgement is made at the read, from the store and the disk: a record that is in
  the store already needs no new import. A `file:` or `symbol:` record is a name that many records share, so the record
  that names it says where its path lies.
- **The judgement errs on the side of the list.** A path is asked as written and without each `:`, `@` or `#` suffix
  (`norn::checkout::forms`), for every record. A pattern is asked by its folder, and stays out when the list names
  anything below it (`checkout::pattern_folder`, `DenyList::names_below`). A locator is a path when it has a `/`, or is
  one word whose name has a dot (`write::research::names_a_file`). A path of the whole org also stays out when an entry
  of the list at or below the records' folder, or below a repository of it that is a link out of it, ends as the path
  or a leading part of it does (`DenyList::names_ending`; a pattern's folder too, `DenyList::names_within`): no walk of the
  disk finds every nested repository. The linked worktrees of the repositories are read from their `.git/worktrees`
  (`records_folder::worktrees`), and one that lies outside the records' folder is judged as a checkout of its own. One
  below the folder is not: there are often hundreds, and the entries below the folder are compared already. Limits: a
  folder entry that holds a whole worktree below the records' folder does not hide a note that names a file only that
  worktree has; and a worktree outside the folder that no repository directly below it lists (one of a nested
  repository, or of a repository elsewhere) is not judged. The mirrors' folder is taken as the records' folder only when it is certain
  (`records_folder::certain`): a repository lies directly below it, or it is one that lies in no other.
- **Authority.** `rule` (the user's own words are in `source.words`), `fact`, or `observation`. A capture writes only
  observations, as candidates. A rule is rewritten, forgotten or replaced by the user or the hub only.
- **Writes.** `write::memory::write` checks the name, the secrets (`runstav::secrets::looks_like_secret`) and the
  self-contained rule (`write::selfcontained`: no outside-context phrase, no bare pronoun first, 4 words at least).
  Adoption (`adopt`) skips the last: a file written before the rule stays as it was. One fact is one record: a write
  under the same name updates it; a write under a new name that is at least 60 % the same words (name and description)
  as an active memory is refused with that memory's name, unless the writer sets `new=true`
  (`write::memory::near`).
- **The import.** `drgnx records adopt FILE…` (the memory files under `kb/memory/`) makes one record for each file
  (name, type, description, body, `[[links]]`) with no mirror. The record's time is the later of the file's own
  `modified:` and `updated:` lines, else the time of the file's last git commit, else the file's time on disk: never the time of the import. A file that
  does not parse is refused by name with its reason. A second run changes nothing (same text, no new row). The report
  lists the adopted files and the refused ones, so files in equal records out plus refusals. A header line that no
  record keeps is named by its key, on a dry run too (`not kept: x, y`). `metadata`, `node_type` and `originSessionId`
  are not named: the agent's harness writes them.
- **The brief.** A session starts with a pointer (`memory op=recall`, `read`, `write`) and a few memories in short form
  (one line each): the user's rules, what is known of the user, and the facts for the work, under a byte budget
  (`stjorn::recall::BRIEF_*_BYTES`; the rest says how many more there are). Everything else is `memory op=recall`.
- **The export.** `drgnx memory export` prints every active memory as the text of a file; the user redirects it. The
  hub writes no file of its own.
- **Research.** `head`, numbered sources (`- S<n> …`), `tail`. A source is a record keyed by its locator, so two
  researches share one. A claim is a numbered item with an `[S1]` citation; adoption makes each cited claim a finding
  (`first-hand`, or `secondhand` when its source was read by snippets).
- **Hook.** `agents hook pre-edit` asks `records/mirror-kind` and sends a write of a memory or research file to
  `memory/write hook-write`. The hub parses the text the write would have made and writes the record as the agent
  (`stjorn::memory`); an agent's file write is never a rule. The header's date and the answer's `not kept: x, y` are
  as in the import.
- **Recall** (`stjorn::recall`): keywords over the records and the entities' aliases are two routes, and Hrafn's
  answer over the research files (a mirror row maps a file back to its record) is a third; the routes are fused by
  rank. A memory has no file, so the meaning route (vectors) covers research only until the records are indexed. Only `active`,
  in scope, not `do_not_recall`. A hit pulls in the memories that share an entity or an anchor file. A task's dead ends
  come first. The episodic tier (old sessions) is for the user only: it answers only when no record does and carries no
  authority. No list can judge a transcript, so `past::search` and `past::open` refuse every caller but the user, and an
  agent that asks for the tier is told why. Nothing is
  cached.
- **Health** (`stjorn::health`): the weekly check (the hub's timer, a stored last-run time) and `why` (`stjorn::why`).
- **The memory root** (`records::memories::memory_root`, the one owner): the org folder a memory works in. It comes from
  an adopted mirror, else from the file's own `kb/` or `docs/` ancestor, else the typed `NoMemoryRoot` (a memory is a
  record with no mirror, so an org may have none). Without a root the weekly check and recall run without the file routes
  (anchor files, Hrafn's file search) and the weekly check logs the reason; a hooked write of a file under no `kb/` or
  `docs/` is refused with it.

## Estimates and actuals

`work op=status` adds four fields per plan (`norn::read::actuals`):
- `estimate_days`: the sum of its tasks' `data.estimate_days` (absent when none has one);
- `actual_days`: the time spent so far, in days of wall time: each lane version that was `working` with the task as
  its `current`, from that version's tx to the next one's (the current version to now), plus each run `ran_for` the
  task (`data.started` to `data.ended`);
- `forecast_days`: the open tasks' estimates times the plan's calibration, the sum of its closed tasks' actuals over
  their estimates (1 with no closed task that has both);
- `critical_path`: the longest chain of open tasks through `blocks` links (blocker first) by calibrated estimate; a
  cycle is cut where it closes, and of equal chains the first in the plan's order wins; absent when no open task has
  an estimate.

The calibration is per plan: the plan's own closed tasks are the history it learns from.

## Comment anchors

A paragraph comment's thread (hub.md, "Paragraph comments") keeps where it sits as its `comments_on` link's data,
`{heading, key, quote, state}`, and finds its place again each time the record's file syncs.

- **Paragraphs.** The record's text (its file, the view header left out; a record with no file, its body) splits into
  paragraphs: runs of non-blank lines, a fenced block as one. Heading lines are not paragraphs; each paragraph carries
  the headings above it, outermost first.
- **Key and quote.** The key is 16 hex digits of the SHA-256 of the paragraph's text with its whitespace folded, so a
  reflow keeps it. The quote is that folded text, cut at 200 characters. `comments/add` finds the paragraph by `key`,
  or by `quote` (the first paragraph whose text holds it); a comment on no paragraph is refused.
- **Re-anchoring.** After each sync of a file (`Views::sync`), every thread on its records is aligned again
  (`work::comments::realign`):
  - by key: as it was (`here` or `moved`; a `removed` thread whose paragraph is back is `here`);
  - else the paragraph most like the quote by words (`similar`'s ratio over the words alone, spaces not counted, at
    least 0.4; under the same headings on a tie): `moved`, with that paragraph's key, quote and headings;
  - else `removed`, with the quote, key and headings kept.

  A changed anchor retires the link and makes it again, so the link's history keeps each place. A thread is never
  dropped.
