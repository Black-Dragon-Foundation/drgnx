# Agents in the editor: drawing developer notes

## Measurements: how agent ranges are drawn beside the change marks

Measured in the GUI harness (`test/ui/agents-editor-gui-test.el`, mutter, Glitnir, dark and light themes, scale 1 and 2,
120-row window, 5 agents, 20 ranges of 40 lines).

- **Visible-rows rebuild** (one gutter overlay and one ring overlay per visible row, slots reused): p95 0.36 ms at
  scale 1, 0.56 ms at scale 2 (bar 2 ms).
- **Redisplay cost the overlays add** (60 scrolls, p95): bare 3.5 ms; gutter overlays alone 3.8 ms; ring as a card
  `:box` alone 8.9 ms; ring as a background tint alone 3.6 ms. The boxed ring is the costly part, not the gutter.
- **Fringe owner beside a change mark** (measured with diff-hl, which the change marks replaced): an agent's `before-string`
  fringe overlay on a line another mark also draws shows the agent's bar when it is created after that overlay, or has a
  higher `priority`; created before it at equal priority the other wins. With the other mark skipping agent lines the
  agent always owns the line.
- **Margin form** (terminal): a one-column left margin with a `(margin left-margin)` before-string draws on the marked row
  and not on its neighbour.

## Verdict

- **Ring rows use the background-tint form, with no `:box`.** The rebuild passes its 2 ms bar in both forms (0.36 ms at
  scale 1, 0.56 ms at scale 2), but the card `:box` form adds about 5 ms per redisplay over bare (8.9-9.4 ms against
  3.5-3.7 ms p95), which alone breaks the +1 ms budget against no agents. The tint form costs +0.1-0.9 ms.
- **Fringe owner beside the change marks:** they skip agent lines (`drgnx-hunks-skip-line-function`), and the agent's
  `before-string` overlay gets priority 100. The skip alone won in every mode measured; the priority covers creation
  order. The user's own changed lines keep the change marks.
- **Terminal:** a one-column left margin with a `(margin left-margin)` before-string.

## The client

`modules/tools/drgnx-agents-editor.el` is the module. Its core, `drgnx-agents-editor--core-step (state event)`, is pure and
returns `(state . effects)`:

- events: `watch`, `unwatch`, `frame`, `delta`, `buffer-changed`, `restart`;
- a delta whose `version` is not newer than the state's is dropped; one whose `base` is not the state's version asks for
  a full frame (the effect `call-watch`); a frame or delta whose `doc_version` (the edit history's version of the
  buffer: the hub names its last batch's `version` for a tracked buffer, the watch's otherwise) is older than the
  buffer's last change sent to the hub (`drgnx-agents-editor-note-change`, from `drgnx-history-drained-functions`'s
  counter) is dropped; after a restart no delta has a base;
- the shell watches a file buffer when a window shows it (`window-buffer-change-functions`,
  `window-size-change-functions`), unwatches it when none does, and asks again from `drgnx-hub-connected-functions`.

`drgnx-agents-editor-frame (buffer)` is the cached frame. Frames are applied at once, by calling
`drgnx-agents-editor-apply-functions` with (buffer frame); the hub already coalesces them to one per 50 ms. The module
sets `drgnx-agent-identity-watched-function` to the ordinals present in watched buffers and clears it when it goes.
`drgnx-agents-editor-probe` times N frame applies (the probe for `agents-cursor-tick`; the verdict waits for the gate).
The hub's `agents/buffer/watch` and `agents/buffer/unwatch` come with the hub's buffer view; until then a call finds
no method and the buffer simply has no frame. The rows that need the hub's methods (`agents-editor-hub-test.el`, the
[B] row of the client) come with the hub's buffer view (the presence area); the [A] and [D] rows run on fed frames.

## Drawing: `drgnx-agents-editor-draw.el`

The draw file adds itself to `drgnx-agents-editor-apply-functions` and draws from the frame alone.

- **Bars:** an `editing` agent with a line gets one agent cursor (`modules/ui/drgnx-agent-cursors.el`) at `(line_end, col)`. It is put once (with the
  colour string resolved from the identity face) and moved afterwards with `drgnx-agent-cursor-move-now`, which moves
  the same overlay at once instead of waiting for the cursors' 50 ms flush. `drgnx-agent-identity-cleared-hook` (run by
  `drgnx-agent-identity-clear`, so at every theme load) puts every bar again with the new colour and clears the tints.
- **Rings:** `reading` and `pending` agents with a line range. One overlay per visible row of each range, taken from a
  buffer-local pool and moved, rebuilt on `window-scroll-functions`, window size changes and each frame. Reading is a
  background tint (the agent's colour mixed into the default background with `drgnx-color-mix`); pending is a dashed
  underline in the colour. No `:box`: see the verdict above.
- **Projected** agents (another worktree) and file-only reads (no `:line`): no bar, no ring. A projected agent has one
  `after-string` tag overlay at the end of its mapped line.
- **Tags:** `drgnx-agents-tags` and `drgnx-agent-cursor-keep-label`: `always` keeps every tag on, `never` turns the cursors'
  tags off, `activity` leaves their 2 s after a move; a shared identity face or `drgnx-agents-editor-followed` keeps
  a tag on. Without Glitnir the tag text is the bar's `help-echo`.
- **Positions, not lines (offload step E):** the hub puts the buffer positions of its lines on the frame
  (`editor::marks::place`, hub.md "Editor marks"): `:pos` (the bar), `:line_pos` and `:end_pos` (the ring's first and
  last row, the projected tag), `:symbol` (hrafn's outline of the text the hub holds) on each agent, and `:start_pos`
  and `:end_pos` on each gutter range. Lisp counts no line and walks to none from the top: it moves overlays to
  positions and, on a scroll, walks only the visible rows, telling each by the position its line starts at (as many rows as the window's pixel height holds at the buffer's text scale: the window's line count is in the frame font's lines). A frame
  with no positions (a text over the hub's marks limit) draws nothing.
- **Gutter strip:** the frame's `:gutter` ranges become a list of strips (`--strips`, start and end positions), one
  `before-string` overlay per visible row at priority 100 (the fringe spec in GUI frames, a `(margin left-margin)` display in terminals, where the buffer
  also gets `left-margin-width` 1 for as long as the table is not empty). The first row of a changed range uses the
  identity's gutter shape; pending and conflict rows keep the hollow and hatched shapes, so the kind stays readable.
  Hover text is the frame's `help` as the string's `help-echo`.
- **The change marks** (`modules/extra/drgnx-hunks.el`): `drgnx-agents-editor-draw--owns-line-p` is set as
  `drgnx-hunks-skip-line-function` through `drgnx-module-set` (undone with the module); the change marks call it with
  the position a line starts at. It reads the cached strips, nothing else. When the table comes or goes the buffer's change marks are drawn again (`drgnx-hunks-redraw`), and on
  teardown every buffer's are.
- **The agent line (`drgnx-agents-editor-line.el`):** `drgnx-chrome-add-tail-provider` (depth 30) registers
  `drgnx-agents-editor-line--provider`; the chrome's provider list (`drgnx-chrome-tail-providers`, depth order) is a
  `(:eval ...)` after the breadcrumb that joins the providers' strings, each a function of the window, run in
  redisplay, answering from cache. The large-file header (depth 10) and sticky scroll (depth 20) are providers too;
  `drgnx-chrome-header-tail` still works as a buffer-local construct after the providers. At each frame the line's
  strings are built once per agent (the symbol is the frame's `:symbol`: the hub names it from hrafn's outline of
  the text it holds, kept per file, text and line, so Lisp asks nothing and runs no `add-log-current-defun`; a
  projected agent shows none);
  the plan entry, else the step title, truncated to 40 columns; `%` doubled); redisplay only picks the entry nearest the window's point, so the same string object comes back until the
  next frame. `drgnx-chrome-short-breadcrumb-functions` shortens the breadcrumb to the file name while the line shows.
  `drgnx-agents-editor-line-probe` times the build and a provider call (the probe for `agents-line-tick`; the verdict
  waits for the gate).
- **Badges, the status segment, who is here (`drgnx-agents-editor-here.el`):** the workspace presence
  (`agents/presence/subscribe`) is the hub's view model `agents-here` (below). Three things are made from it, none in
  redisplay: the badge string per user path (files: agents with a `pending`, `write` or `edit` entry, three marks with
  their initials then `+N`; folders: every ancestor up to the root, one mark per agent), the who-is-here rows (each
  session's newest entry) and the status string (eight marks, `+N`). A file in a linked worktree lands on the user's
  tree (the hub works that out); it is shown only when that checkout is a workspace root. Without Sjá nothing of
  this is shown. In the Explorer
  the hub puts the ordinals on the row (`drgnx-agents-here`, hub.md "The Explorer's listing as a tree") and
  `drgnx-agents-editor-here--explorer-badge`, on `drgnx-explorer-badge-functions`, makes the badge and
  `drgnx-agents-editor-here--explorer-badge-widths`, on `drgnx-explorer-badge-width-functions`, says how wide it is
  drawn (the env's `badge`, so the hub ends the name short of it); turning the module on or off sends the Explorer's env
  again (`drgnx-agents-editor-here--explorer-env`), so that room follows at once (the Explorer of a
  remote root, listed in Lisp, shows none); the status bar through `drgnx-statusbar-define-segment` and `agents-here` set after
  `agents` in `drgnx-statusbar-left`. Ordinals are the hub's: the client keeps each session's `(ordinal .
  last_active)` from its `agent` snapshots (and `agents/list` at setup and on each new connection), forgets a session
  whose snapshot has no ordinal (it ended), and sets both `drgnx-agents-editor-here-ordinal-function` and
  `drgnx-agent-identity-sessions-function` (identity's reuse past capacity) from it; an agent the hub has not named yet
  has no mark and no who-is-here row until its snapshot comes, and a change of ordinals rebuilds the three;
  `drgnx-agents-editor-here-paired-function` (a ring on a paired agent's mark) is nil until the pair feature sets it.
  `work-who-is-here`, called interactively, ends in `drgnx-agents-editor-here-show`: a small list window
  (`drgnx-agents-here-mode`, placed in the popup lane, buffer `*drgnx agents here*`), one row per agent with the
  identity's mark and face. Its keys are registry commands on the mode's map, so the profiles bind them:
  `agents-here-follow` (RET), `agents-here-panel` (`o`, `drgnx-agent-panel-open` with the hub's session id) and
  `agents-here-quit` (`q`). The list is plain text drawn once per call; teardown kills it.
  **The hub's view model:** the subscription names the view `agents-here` and first sends `view/env` for its one class, `data`
  (the rows are data, never drawn). The hub built the model and the rows (`ratatoskr`'s
  `work/presence/here.rs`, switched off in the ratatoskr split and deleted): a node `a:SESSION` per agent (its newest entry; fields `session`, `ordinal`, `mode`,
  `file`, `line`; the list `agents` in ordinal order) and `p:PATH`, of kind `file` or `folder`, per file an agent is
  pending, writing or editing and per folder above it up to the root (fields `path`, `ordinals`; the list `paths`);
  only paths that land in the workspace's roots. Each row holds only its key and text, which changes with what the
  node shows. The patches go through `drgnx-view-apply-patch` into the hidden buffer ` *drgnx agents here rows*`,
  whose `drgnx-view-patch-apply-function` keeps the keys they name; `drgnx-agents-editor-here--take` (a timer of 0 s)
  draws the buffer, so the model the patch names goes into Sjá, and reads the model: the badge of each path named
  and, when an `a:` row changed, the who-is-here rows and the status string. An edit costs the nodes it names, not a
  rebuild; `agent-presence` is left to the cursors. A new hub's reset replaces everything held. The list window
  is drawn here from the model's agents, since an ordinal's mark and face are this frame's.
- **Follow (`drgnx-agents-follow.el`):** `drgnx-agents-follow-start SESSION [HERE]` asks the hub `agents/follow {view,
  session}` (view ids `follow:N`, one follow at a time; the hub is asked again on every connection) and sets
  `drgnx-agents-editor-followed`, so the agent's tag stays on. The `agent-follow` events of that view move a side
  window (or, with HERE, the selected window): the file is opened by `drgnx-agents-follow--open` with
  `enable-local-variables` `:safe`, `enable-local-eval` nil, `drgnx-large-file-open` `auto` and `eglot-ensure` made a
  no-op while it opens; a buffer the user already has is shown as it is. Buffers it opened get
  `drgnx-agents-follow-mode` (read-only, edit commands remapped to `drgnx-agents-follow-edit-hint`) and are killed
  at the end if unmodified. A `changed` event reads the file again with `insert-file-contents` REPLACE after
  `set-visited-file-modtime` (without that the read asks about the supersession); point moves with
  `set-window-point`, and the window scrolls only when point leaves its middle third. The header is the window's
  `header-line-format` parameter, rebuilt per event. Navigation is any command in the window that is not one of
  `drgnx-agents-follow--own-commands` (a buffer-local `post-command-hook`): it sets `--detached`, which stops moves and
  file switches (a refresh of the shown file still happens) until `F`. Following in the selected window uses a
  global `post-command-hook` function that ends the follow, added at start and removed at stop. The keys are the
  profiles' rows for `agents-follow-resume`, `agents-follow-stop`, `agents-follow-panel` on
  `drgnx-agents-follow-mode-map`; `agents-follow-here` is in the palette.
- **The wheel (also `drgnx-agents-follow.el`):** `drgnx-agents-take-wheel` (`agents-take-wheel`; `agents-follow-wheel`
  is `W` in the follow window, `work-take-wheel` keeps `W` in live files and calls it) asks `agents/wheel/take` on the
  subscribed connection and records the buffers it was taken from in `drgnx-agents-follow--wheel`; they stay
  read-only until the `agent-wheel` event says `held`, and lock again on `free`. While held, the same command gives
  the wheel back (`agents/wheel/give`). `wheel-save` (sent only for a session in a worktree of its own) is answered by
  saving every modified buffer under that worktree inside `drgnx-with-no-prompts` and replying
  `agents/wheel/saved {req, unsaved}`; a give the hub refuses reports those files. A chat gets no `wheel-save`, so its
  buffers are never saved here. The session for a wheel key comes from the follow window, a live file, the panel or the
  who-is-here row. The interim `agents/pause` + `after-save-hook` of the Work space is gone.
- A buffer that stops being watched (`drgnx-agents-editor-unwatch-functions`) or is killed loses its bars, ring
  overlays and tags.

## Probes recorded for the gate

Recorded in the GUI harness (`agents-editor-gui/p3-drawn-frame`, mutter, Glitnir, dark and light, scale 1 and 2; five agents,
three gutter ranges, an 80 to 95 row window). These are readings; the verdicts wait for the gate.

- `agents-cursor-tick` (the frame apply: bar, rings, tag, strip, line table): p95 0.2-0.36 ms.
- `agents-gutter-tick` (a scroll's visible-rows rebuild): p95 0.07-0.11 ms.
- Pixels: the strip shows the agent's colour in the fringe of its lines and not elsewhere; the read range's rows hold none
  of the default background along their text, in both themes at both scales.
- `agents-line-tick` has its probe (`drgnx-agents-editor-line-probe`) and no GUI reading yet.
- `agents-follow-tick` has its probe (`drgnx-agents-follow-probe`: N follow moves and a refresh of a 3,000-line file) and no GUI reading yet.

## Not yet in this branch

- The rows that need the hub (`agents-editor-hub-test.el`, the client's [B] row, and the Explorer's
  `badges-land-on-the-users-tree-for-a-worktree-agent`) come with the hub's buffer view and presence feed; the same
  mapping is tested here with a real git worktree.
