# Performance

> **Retired in part (the Emacs framework).** The timing lanes, budgets and history here were measured in a GUI Emacs
> session (`bin/drgnx perf`), which is no longer in the repository. The Rust measurements are `cargo xtask measure` and
> the benches under `crates/*/benches`. The page stays only until its remaining parts are moved or deleted.

drgnx is measured, not guessed at: every interaction it cares about is timed in a real GUI session (the
[harness](harness.md)), judged against budgets, and kept in a history.

```
drgnx test --perf           every workload; fails when a gated budget (allocation, CPU, rows) breaks; wall clock is reported;
                            what got worse than the local history is printed
drgnx test --perf --audit   the workloads with every hook function timed: judged on the hook budget only
                            (also `drgnx test --container --perf --audit`, on the lab image)
drgnx test --soak [MIN]     the input workloads in a loop for MIN minutes (30); fails when memory grows
drgnx test --day [MIN]      the synthetic day (below): a pinned session of files, Org, eglot, vc-git and transcript replays
DRGNX_STARTUP_TRACE=FILE    emacs --init-directory …/init: where startup time goes, written to FILE
DRGNX_PERF_WORKLOADS='A B'  only those workloads (space-separated names from the table below; unset: all; a typo is an error).
                            A partial run is judged against its own budgets and writes no history line
DRGNX_PERF_RESULTS=FILE     write the results as JSON: every metric (wall clock included), each workload's calibration,
                            the Emacs version and the commit; a workload that errors, the session gone included,
                            is an ERROR row and the file is still written
DRGNX_UI_MAX_RUNTIME=S      the run's session lives S seconds; unset: 600 plus 45 a workload selected (every workload runs in
                            one session; the harness's 1800 s default ended a full run). The output names the limit
DRGNX_RATATOSKR_STALL_FILE=FILE  the workloads' hubs append their stall reports to FILE (hub.md, the stall watchdog);
                            `--container` mounts its folder at /stall; DRGNX_RATATOSKR_STALL_MS=MS their threshold
                            (a test-hooks hub's default: 250)
DRGNX_UI_SIZE=WxH           the perf sessions' monitor size (default 1400x800); DRGNX_UI_SCALE=S their scale (a session
                            that cannot apply it fails to start: exit 1, nothing measured)
DRGNX_MODAL_ELPA=DIR        a package directory with evil (see below): adds the three evil workloads
```

## What is measured

| Workload | What it does | Measured |
|---|---|---|
| typing | 186 characters into the middle of a ~140k-line Emacs Lisp file | input latency (p50/p95/max), GC count, time and each pause |
| scrolling | 30 pages down and up in the same file | input latency |
| tabs | 20 next-tab switches among 20 open files | input latency |
| explorer | focus the Explorer, 10 rows down (each one moves), back. On the hub's rows a key costs 3286 objects (p50; the Lisp listing's 2509): Sjá's navigation hands back fresh Lisp values each key (the selection's id, the class changes) and the selected row's tail is drawn again in the selection's face | input latency |
| agent-typing | typing while an agent streams a reply (the Agents list is shown): a `ratatoskr-mock acp` in a Ratatoskr hub, the editor's session a mirror of the hub's (see "The agent workloads" below); the turn takes three seconds (checked: its `stop` entry is not in the mirror yet at the end) | input latency |
| code-scrolling | `<next>`×30 then `<prior>`×30 through the 12k-line fixture with sticky scroll and indent guides (when installed) on — smooth scrolling is on but pixel scrolling is a wheel's, not `<next>`'s | input latency |
| debug-gutter-scroll | as code-scrolling (without sticky scroll and guides), hunks' margin claimed (a file that shows hunks), with the breakpoint column on and 300 breakpoints of every kind and the hover pool laid out (the hub answered by a store in the session) | input latency; p50 at most the larger of 5 % and 0.3 ms over debug-gutter-baseline in the same run (`drgnx-perf-run--relative-fails`, judged when both ran) |
| debug-gutter-baseline | the same file and keys with hunks' margin and the breakpoint column claimed and empty, the column off: what a user sees when a session starts in a file that shows hunks (see "The breakpoint column's margin" below) | — (the 5 % rule's base) |
| debug-ruler-baseline | debug-ruler-scroll with the ruler off (`drgnx-debug-overview-ruler`): the same narrowing, breakpoints, column and keys (see "The overview ruler" below) | — (the ruler's rule's base) |
| minimap-type-baseline | the typing workload's keys in a 10,000-line file (the fixture's first 10,000 lines) with Nidhogg's line model off | — (the line model's rule's base) |
| minimap-type | minimap-type-baseline with the line model on | input latency; p95 at most 0.3 ms over minimap-type-baseline in the same run |
| minimap-type-250k-baseline | the typing workload in the whole fixture (about 250k lines, the minimap's density limit) with the line model off | — |
| minimap-type-250k | minimap-type-250k-baseline with the line model on | input latency; p95 at most 0.3 ms over its baseline |
| lines-gc-baseline | minimap-type-baseline with 20 more buffers holding the 10,000 lines, no models | — |
| lines-gc | lines-gc-baseline with a line model in each of the 20 buffers (Rust memory, outside the GC's heap) | GC pause p95 at most 1 ms over lines-gc-baseline |
| lines-build-1mb | the line model's first build of 1 MB of the fixture, synchronous (`nidhogg-lines-enable` with WAIT) | milliseconds (budget 25) |
| minimap-peek | a dwell on line 120 of 200 to the minimap's peek shown (`glitnir-minimap-event`, then a redisplay), 20 times | milliseconds, max (budget 80) |
| lines-memory | the line model of the whole fixture | bytes a line (budget 40) |
| classes-1mb | 1 MB of python, the first whole-text class pass (`nidhogg-treesit-refold` with a highlight query, then its idle slices, `nidhogg-treesit-highlight-slice` at its default), 100 times; needs the python grammar (`test/packs/ts-grammars.sh`, which `--container --perf` runs) | the refold and its first slice p95 at most 40 ms; an idle slice p95 within a frame (16 ms); every line with text coloured (`rows_missing` 0); ceilings on the whole pass (p95 250 ms) and its CPU time (p50 250 ms, measured 174 and 168) and its Lisp objects (2000) |
| fold-reparse | 15,000 lines of python folded by the pack's query (`drgnx-fold-ranges`), 200 one-character edits each parsed at once, every other one with the fold query off | the folds' share of an edit (p95 with them minus p95 without) at most 2 ms (measured 0.1); the Lisp objects an edit makes at most 100 (measured 37) |
| minimap-baseline | the fixture narrowed to its first 10,000 lines with Nidhogg's line model on, scrolled as code-scrolling | — (the minimap's rule's base) |
| minimap-scroll | minimap-baseline with the minimap open (Nidhogg's `glitnir-minimap`, 120 px, the default face's colours: its check needs Glitnir) | input latency; p50 at most the larger of 5 % and 0.3 ms over minimap-baseline in the same run |
| sticky-lines-baseline | minimap-baseline's file and scroll, no sticky card | — (sticky-lines-scroll's baseline) |
| sticky-lines-scroll | sticky-lines-baseline with a card of 2 sticky lines over the window's top rows (`editor/sticky`'s child frame, F6) | input latency; p50 at most the larger of 5 % and 0.3 ms over sticky-lines-baseline in the same run |
| sticky-first-show | one card of 2 sticky lines shown (`drgnx-sticky--fill`) into the hidden card the `lines` style makes after a window change (`drgnx-sticky--resized`), through the redisplay that draws it, 20 times; the making of that hidden card alone (`make_ms`), off the show's path | `show_ms`, the p50, milliseconds (budget 30); `show_p95`, `make_ms` reported; an error when no card is made or shown |
| debug-ruler-scroll | the fixture narrowed to its first 10,000 lines with 200 breakpoints (one every 50 lines) in the column and the overview ruler (Nidhogg's `glitnir-ruler`: its check needs the feature), scrolled as debug-gutter-scroll | input latency; p50 at most the larger of 5 % and 0.3 ms over debug-ruler-baseline in the same run |
| debug-edges-scroll | debug-gutter-baseline's file and keys with 200 edges in the window's `glitnir-edges` (Nidhogg's edges: one every 50 lines, three lines down with two bends and an arrow; its check needs Nidhogg's `glitnir--edges`) | input latency; p50 at most the larger of 5 % and 0.3 ms over debug-gutter-baseline in the same run |
| debug-breakpoint-click | the breakpoint toggle (bound to `<f7>` for the workload, a key no profile claims) then `<down>`, 20 times: each a `debug/breakpoints` add answered at once and the column redrawn | input latency |
| debug-step-line | the 12k-line fixture, then F10 120 times: each one `debug-frame` (a step's stop, sent to the starting editor) for the next line, the arrow and band moved, point placed, the window scrolled only when the line left it | input latency; within 16 ms p95 (spec §5) |
| debug-inline | the 12k-line fixture with five breakpoints (three on the lines shown), the column and the overview ruler on, stopped at line 200, then F10 120 times: each one `debug-inline` as the hub sends it for a step (twelve lines' values, two changed), the lines that keep values updated in place, the next added, the oldest gone | input latency; within 2 ms p95 (spec §8, §12) |
| debug-inline-heavy | debug-inline in the fixture with 200 breakpoints (one every 60 lines): the column's hover pool and the ruler's 200 marks drawn again with each step | input latency; within 4 ms p95 |
| debug-toolbar-show | F8 120 times, alternating a `debug-state` with one stopped session and one with none: the toolbar's card shown and hidden (made once, then reused), the status bar's segment and the Paused chip with it | input latency; within 5 ms p95 (spec §12) |
| debug-step-variables | the Run and Debug view (no hub: the hub's model and rows from the workload) with 300 variables and a 10,000-element list in 100 chunks, then F10 120 times: each a step's model diff and rows patch, ten values changed, drawn | input latency; within 30 ms p95 with the hub's half, the bench `debug_view` (spec §7) |
| debug-expand-chunks | the view on a hub (`$DRGNX_RATATOSKR_BIN`, a test-hooks build) whose mock adapter (`ratatoskr debug-mock`) is stopped with 300 variables and a 10,000-element list, open on its 100 chunks; F8 100 times: the next chunk opened from its row (`debug/expand`, the adapter's page, the hub's rows), drawn in the key's command | input latency; within 15 ms p95 (spec §7) |
| view-remove-above | any hub-fed view, here the Run and Debug view's stand-in grown to 6,400 rows (two align stops each, as the hub's rows have), a call-stack frame selected, a row named in Hebrew, the side window at the end; F8 100 times: a page of 100 rows far above the window removed and one added at the end (model and rows), drawn. The check: no overlay per row, paragraphs left to right, the Hebrew row reordered | input latency within 16 ms p95; allocation, CPU and rows set from three pinned runs, like the debug rows (redisplay included: a patch above the window never walks the buffer) |
| view-select-dim | the same view; F8 100 times: the frame selected and searched for, every other row dim, or neither (the class step over 6,400 rows; dim is drawn over runs of whole rows). The check as above: the overlays are bounded by the runs, not the rows | input latency within 16 ms p95; allocation, CPU and rows set from three pinned runs, like the debug rows |
| debug-console-flood | the debug console in a bottom window, F8 160 times: the next of 160 batches of a program's output as the hub sends them (64 KiB, 640 lines of 100 characters, every tenth coloured; 10 MB in all), inserted with the 10,000-line cap | input latency; within 16 ms p95 (spec §10: no command waits past a frame) |
| debug-probe-flood | ten probes on the fixture (recorded runs), then `<f8>` 40 times: each one batch of probe hits as the hub sends them at 2,000 hits a second (100 hits every 50 ms), the line ends' sparklines drawn (the hub answered in the session) | input latency; the batch to the sparklines within 100 ms (spec §19.9) |
| debug-bisect-typing | `<f7>` 40 times beside a bisect's card: each a character typed and a `debug-bisect` event (the card's rows: a head, nine dots, the result and its actions) drawn, as a 3-way bisect's slots end | input latency; keystroke p95 under 16 ms while a bisect runs (spec §19.9) |
| debug-scrub | the stop timeline of a 60-stop run, then `Alt ←` 30 times: each a past stop opened from the hub's answer (its capture and a 2,000-line file as it ran) and drawn with its banner, line and variables | input latency; within 50 ms (spec §19.9) |
| diff-scrolling | `<next>`×30 then `<prior>`×30 through a 10k-line diff in the split layout | input latency |
| typing-with-ghost | the typing workload with ghost text on: a mock model answers every pause at once, the pause shortened to 10 ms so each key asks and the next cancels (checked: it asked) | input latency |
| replace-typing-rows | 22 characters into the fixture while the Search view lists 10k matches in 100 files, the hub searching and streaming the matches as rows (a hub of the workload); the first key starts the search (checked: all 10k found, from `search-grep-done`; the hub sends a window of 200 rows, so the check asks for no minimum of keys typed while it streams) | **Whole operation** (`:complete-kb`, `:complete-cpu_ms`, report-only until the combined pass; measured with `replace-typing` in one session, pinned, on the line image; budgets 16800 kB, 400 ms after the model's lists went out as splices and the line height was read once per pass: 15249-15410 kB, 330-337 ms with `+nidhogg-workers-framing`, 26910 kB, 448 ms without it): old path 76189 kB, 391 ms; hub path 200012 kB, 2887 ms while the hub sent every row and a model per file, 17771 kB, 353 ms with the window (`search/grep-look`) and the model sent as it doubles, then 15.3 MB, 334 ms once a changed list is sent as a splice (the model on the wire is 6.45 MB in 9 sends, from 7.63 MB; a send per file batch was 24 MB and 1735 ms, the editor redisplaying on each; the hub then rebuilt and diffed the whole
model per batch).  Since the model is appended and sent at most once per 100 ms (2026-11-10, pinned, medians of 3):
framing on 9035 kB, 199 ms; off 14694 kB, 297 ms; six model lines.  The model's cadence is reported too:
`:model_lag_ms` (stats: from the oldest model line not yet applied to the drain that applied it; a model the rows
don't name waits one frame after a quiet spell, `drgnx-view-first-delay`, else up to one throttle, `drgnx-view-delay`) and `:cadence` (`:passes` redisplay passes from the first key to the
end, `:model_passes` those whose last hub input was a model line alone, `:model_windows` the windows those redrew,
`:model_lines`, `:model_bytes`).  The per-key rows below stay as they were, report-only.  `:alloc :p50` 4134 objects per command (a tenth of `replace-typing`'s 41340, the plan's target), `:cpu_ms :p90` 4.0, `:rows` 1, all report-only until the render offload's combined pass.  Measured once (2026-11-08, Nidhogg's line image, 4 CPUs): 5996 objects, cpu p90 3.21 ms; `replace-typing` in the same session 6073: the target is not met on this metric, the 41340 follows a slow runner's wall clock (see below).  A memory profile of the rows run (`DRGNX_PERF_PROFILE=1`) puts most of its bytes under `accept-process-output`, but that figure is mostly not the stream being read and parsed: every read of a process makes a 64 KiB buffer (`read-process-output-max`, `SAFE_ALLOCA` in `read_process_output`, above the alloca limit so a malloc) and the memory profiler counts it per read (168.5 MB under it for 1.87 MB of wire in 2817 events is 2817 x 64 KiB; inferred from that arithmetic and the source, not yet counted with `strace`), and on the framed path no JSON is parsed in the filter at all.  Judge heap pressure by `memory-use-counts` (`:alloc`, `:complete-kb`), not by bytes under a profiler frame; the per-key objects are the key command, redisplay and the draw slices between keys, Lisp work on either path |
| live-view | the typing workload's 186 characters while the Live view, beside the file, shows a mock browser's JPEG frames as wide as the view asked for (as Chrome sends them), 30 a second, each sent once the last was acknowledged (two frames that differ, chosen by the count of frames drawn so that each drawn frame differs from the last, as a page's frames differ, so the last frame can stay cached as the next one's stand-in; the mock runs in the same Emacs, so their messages and websocket frames are made once; without ImageMagick the frames are a few bytes no decoder takes, so drawing costs less) (checked: frames were drawn) | input latency; measured `:live :blank` (redisplays that drew a frame's space with no picture: a decode Nidhogg's image worker deferred, drawn without the last frame as its stand-in; 0 without the worker), `:frames`, `:deferred`, `:timing` (Nidhogg's `nidhogg-workers--test-image-timing`, when the build has it) |
| agent-settings-open | the Claude Code settings page opened and drawn (`redisplay`) against a fixture home: a 5 MB `.claude.json` (300 projects with history), 50 MCP servers and 200 skills; three runs | milliseconds until drawn (budget 150) and the processes started (budget 0: opening the page starts nothing) |
| settings-start | `settings.el` with 200 entries (100 of defined options, 100 of packages not loaded; no `:set` functions) read and applied as at a second start; three runs | milliseconds (`:read_ms`, budget 2) |
| settings-page | the Settings page opened and drawn with 5,000 customizable variables added to the session's own, then the name of one typed into the search a character at a time | `:open_ms` (budget 100), `:key_p50_ms` and `:key_max_ms` (a keystroke with its redisplay; the worst, budget 16), `:key_search_max_ms` (the search without the redisplay) |
| settings-prov | a 500-line `config.el` (a header, ten `load`s of small libraries, 97 blocks of a function, a managed variable's `setq` and an `add-hook`) loaded plain and with provenance, interleaved, nine rounds | `:prov_pct` (budget 5), `:load_ms`, `:prov_load_ms`, and `:cold_extra_ms` (what the first, uncached load adds) |
| settings-sync | the settings index written for 200 fixture packages of three files each | `:index_ms` (budget 2000) |
| settings-open | 30 files in a project with a shared and a private workspace file and a language override, opened with the workspace and language layers in and out, interleaved (the layers are checked to have applied) | `:open_on_ms`, `:open_off_ms` (medians per open) and `:delta_ms`, what the layers add (budget 1) |
| remote-typing | the typing workload's 186 characters in a local file while the Explorer lists a mock-method root (test/fixtures/tramp-mock.el: a real TRAMP connection to a local `sh`) and its connection is dead, the segment showing it lost (checked: nothing was sent to the remote, the connection stayed dead) | input latency |
| typing-with-index | the typing workload's 186 characters with the search module on and the drgnx repo indexed by the hub (Hrafn): tier 1 is finished before the keys, tier 2 runs while they are typed (checked: the hub still holds the chunks) | input latency |
| typing-evil | the typing workload with Vim keys: `i`, the same six strings, `<escape>` (checked: typed, back in normal state) | input latency |
| motions-evil | a 5000-line copy of the fixture, normal state, from the middle: `j`×20, `w`×20, `}`×10, `C-d`×5, `C-u`×5 (checked: point moved) | input latency |
| explorer-evil | the explorer workload with Vim keys: `SPC E`, `j`×10, `<escape>` | input latency |
| window-switch | `C-x o` ×50 across three editor groups showing one file, with the left dock, the panel and the right dock shown (checked: the selected window changed 50 times) | input latency |
| terminal-typing | 6 × 20 characters (`echo hello world 123`) typed into drgnx's terminal in the panel running `cat` (no shell, so no shell configuration; the tty echoes every key and the hub's terminal worker draws it; the workload starts its own hub, the worker beside it, and runs `tools/term` on it) | input latency |
| terminal-output | the same 120 characters typed into the fixture while drgnx's terminal in the panel streams `seq 1 2000` in a loop (checked: the terminal is open, its window is shown and its text changed while typing) | input latency; the terminal's draws (`:slice_ms`, `:draw_kb`) and the session's allocation in MB/s (`:alloc_rate`) while it streams |
| terminal-output-10mb, terminal-output-100mb | `cat` of a 10 MB (100 MB) file of numbered lines in a new terminal in the panel, then a mark; no keys | `:wall_ms` from the start to the mark on screen, the draws and `:alloc_rate` |
| terminal-echo | terminal-typing end to end with load: the 120 characters typed into a terminal running `cat` in the editor area, below the window that shows the 30 mock agents' Work map (nothing opens over the map: the frame would leave layout Work), while they stream (the 30-agent fixture's hub) and a second terminal in the panel runs the `seq` loop; one hub carries the agents, both terminals and the keys | input latency (the key read to its echo drawn) |
| terminal-echo-idle | the same with nothing else running | input latency |
| terminal-flood | the terminal in the panel streams `seq 1 2000` in a loop for 10 s and no key is typed: the measure is only the wait, so a profile (`DRGNX_PERF_PROFILE=1`) shows the stream's decode and the draws | `:alloc_rate` (MB/s), `:gc_count` and `:gc_pause` over the 10 s, the draws (`:slice_ms`, `:draw_kb`); report-only |
| terminal-backfill | `seq 1 10000` in a new terminal in the panel, timed until the backfill has brought line 1 into the buffer | the draws while it fills (`:slice_ms`); `:lines`, and `:heap_kb` (the live objects a collection finds against before the terminal opened, plus the buffer's text): the 10k terminal's memory, recorded only |
| frames | 5 new frames until drawn | frame time |
| redisplay | 30 forced redisplays of the fixture | redisplay time |
| startup | a drgnx daemon (isolated: its own HOME and drgnx dirs, the harness's environment allowlist) until its server answers (a daemon that never answers fails), 4 starts, the first dropped | server-ready time, modules' time |
| memory | after the workloads, a GC, then one key (`<down>`) and the pause after it, read once the idle collection's timer has given the freed heap back to the system (as it does for a user: `drgnx-gc--idle`) | RSS |

**The agent workload** (`agent-typing`) run a Ratatoskr hub in the session, as the
user's editor does: `$DRGNX_RATATOSKR_BIN` (a build with the `test-hooks` feature, `ratatoskr-mock` in the same folder;
without it the workloads fail and say so) is started with a settings file of its own whose profile `mock` is
`ratatoskr-mock acp --as claude --script FILE`. The script's n-th line is the program of the n-th prompt (`say TEXT`,
`silent SECONDS`: docs/develop/runtime.md), so a turn is the same whatever the prompt says. A prompt past the last
line runs its own words and ends at once, so a script needs a line for every run one mock serves. The session holds
mirrors (`drgnx-agents-mirror-start`). The hub tells of a session's state at most every 50 ms, so a short turn can go
by with no `busy` status: the workloads count the `stop` entries of the transcript to know that a turn has ended (the
check "typed while it streamed" is a turn that has not ended), never the status. The agents and their events are the hub's.

**Code grammars.** A hub parses code with the pack-built grammars; without them its code files read as text, and the
Search view's Pattern and Symbol modes find nothing (`no grammar for rust`), so `search-pattern` and `search-modes` fail
their premise. Build them once with `test/packs/hub-grammars.sh CACHE` (in a container: it needs network, git and a C
compiler) and run with the two variables it prints, `DRGNX_PACK_LOCK` and `DRGNX_PACK_GRAMMARS`: `bin/drgnx test
--container` mounts both folders read-only, and the workloads' hub gets them.

**Input latency** is a command's start until the screen shows it: `post-command-hook` redisplays
before it reads the clock (which leaves fontification and mode-line work in). The latency ends in the hook, not in a
0 s timer: under the harness a timer ran at the next paced input event, so input p95 sat at the tick (40.3 ms at the
0.04 s tick, 30.3 at 0.03; `DRGNX_UITEST_TICK` sets the tick for a probe). Keys arrive one at a time (the harness), so typed-ahead input — where Emacs skips
redisplay — is not covered; the harness's own recorder runs inside the measured span (small).

**Per command** (`drgnx-perf-begin` / `drgnx-perf-end`), from `pre-command-hook` to the redisplay after the command,
three numbers are recorded for each of the commands of a workload:

- `:input`, wall milliseconds, as above;
- `:alloc`, the objects allocated: the seven `memory-use-counts` added, less the 7 conses of the reading itself.
  The same code allocates the same on a quiet machine and a busy one (a timer or a process filter that happens to run
  inside the span adds its own, so two sessions agree to within a few per cent, not to the object);
- `:cpu_ms`, this process's CPU time (`current-cpu-time`).

Each is `(:n :p50 :p90 :p95 :p99 :max :mean)` (nearest rank); **`:p95` and `:p99` are null below n = 100**: the tail of
fewer samples is the maximum or next to it. A run also has `:rows`, the growth of the sum of the row counters
(`drgnx-perf-row-counters`: the Explorer's and the Buffers panel's renders), `:gc_count`, `:gc_ms`
and `:gc_pause`. A perf session runs at drgnx's GC settings, as a user's does (HARNESS-GC-1): the run stops with an error
when its `gc-cons-threshold` is not `drgnx-gc-cons-threshold`.

Every workload runs three times (each with its own setup, its typing fixture reused, everything it opened closed
after it) and the median of each number is kept, so one noisy run never decides.

The typing fixture is `core/` three times with one form of the lab's own between two files near its middle
(`drgnx-perf-run--fixture-spot`); the keys go into that form, six lists deep, the same text in every tree. They used to
go to the fixture's middle line, which moves whenever a core file is added: on a line with too few lists around it,
each `(let ((x` typed left a list open past its form, and Emacs Lisp's font-lock (`lisp--el-funcall-position-p`,
through `forward-sexp`) scanned the rest of the 4 MB file at every key, about one key in five costing 190 to 370 ms,
in every workload that types into the fixture.


## The tiling workloads

`harness/drgnx-perf-tiling.el` (tiling plan, Task 20) runs five rows in a graphical session with the grid on and six tiles (the
side bar, the panel, the right dock and three editors); `budgets.eld` holds their budgets. `tile-switcher-show` opens and closes the
tile switcher 20 times and draws each (`:show :p95` within 50 ms); `tile-focus` is a key (`<f7>`, bound for the workload only) that focuses
the next tile (`:input :p95` within a frame); `tile-move` moves the selected tile beside its neighbour and back, a key each
(`:input :p95` within 50 ms); `layout-restore` puts the snapshot of ten tiles, a file open in each, back five times (`:tiles`, the
median, within 150 ms; the modes the files load are reported as `:mode_load_ms`, never budgeted); `pane-drag` puts the drop hint on a
tile's tab row (`:motion :p95` within a frame) and drops a tile (`:drop :p95` within 50 ms). Each is red under a mutation that
re-applies the whole grid (chrome, sizes, hooks) on every operation. Allocation, CPU and rows budgets follow once their first runs on the
desktop island set them (`drgnx-perf-run-unseeded`).

## The agents-in-the-editor workloads

`harness/drgnx-perf-agents.el` (the session side: `test/fixtures/agents-editor-five-fixture.el`) measures what agents
in the editor, the agent panel and pair mode cost the typing of the user. A hub of the workload's own
(`$DRGNX_RATATOSKR_BIN`, a test-hooks build with `ratatoskr-mock` beside it) runs five mock agents, each in a worktree of
a repository with one 3,000-line file; each makes an edit and then, a second at a time, a chunk and a read of another
offset, as the thirty-agent fixture's agents do. The keys are typed into that file in the editor window (the change marks on). A
workload's setup, `:each` and `:check` call the fixture's premise, which signals when the five agents are not streaming
and says, in tenths of a second since the start, when each one's status changed, when the follow window began and when
the file was visited.

| Workload | Situation | Measured |
|---|---|---|
| agents-typing | `tools/agents-in-editor` on, a follow window on the second agent | input latency, stalls |
| agents-typing-none | the same five agents, the module off | input latency, stalls (the baseline) |
| agents-follow | a follow window moving with an agent while typing, then 20 `<down>` | input latency, stalls |
| agent-panel-stream | the first agent's panel open while it streams | input latency, stalls |
| pair-typing | the fifth agent a paired chat writing the file through the drgnx tool | input latency, stalls, `:pair_applied_ratio` |

Budgets (`test/perf/budgets.eld`): input p95 16 ms and `(:stalls) 0` on each. Two rules compare runs
(`drgnx-perf-run--relative-fails`): `agents-typing` at most 1 ms over `agents-typing-none` in one run, and at least 0.80
of `pair-typing`'s writes applied. Allocation, CPU and rows follow the first runs on the desktop island. The keys of a
workload go to the editor window, never to a follow window: its keys stop the follow and take the wheel, and a stray `x`
or `q` there ended the followed agent's turn (the premise's timeline showed exactly that agent going idle). The paired
chat of `pair-typing` also writes the whole file from a read the hub never served every 5 s; the hub refuses it whole
(the plan's U1), so it is no applied write.

`panel-replay` (no keys; session side `test/fixtures/panel-replay-fixture.el`) measures what one update of an agent's
transcript costs the editor while its panel is shown. A hub of the workload's own runs one mock agent whose first turn
makes about 1,900 entries at once (an answer and a read, 950 times); its second, sent when the measure starts, streams the
synthetic day's recording (`test/fixtures/day/transcript.eld`) at 20 updates a second, a read every tenth chunk, so the
transcript ends near 2,000 entries. The panel shows the session and the mirror holds its transcript. Over 400 updates (at most 40 s) it reports
`:alloc` (objects the update's event handlers made: the mirror's and the panel's), `:draw_kb` (kB each draw of the panel
made: Sjá's batch of the edits it answers, as `drgnx-perf-view-draws` advises), `:updates`, `:patches` (the row patches of the session's transcript view, agent-panel/SESSION, parsed in Lisp or applied by Sjá; not the header's), `:entries`, `:rows` (the panel's lines) and
`:hub_rows` (the hub's rows the panel holds). With the hub's rows an update is either the entries
event (the mirror and the panel's own state) or the panel's `view-patch` (the rows inserted). The paired old-path row
(`panel-replay-old`) is retired with the path.
Report-only until the render offload's combined pass.

The conformance rows `editor/cursor-latency` (the hub's virtual clock: a move reaches the watcher within 100 ms) and
`pair/write-latency` (the clock never advanced: nothing in the write's path waits on a timer) hold the hub's side; the
GUI scenes `agents-editor-gui/p3-drawn-frame` (agents in the editor) and `p3-agent-panel-scene` (the panel) draw each look
in the dark, the light and the high-contrast theme at the session's scale (`DRGNX_UI_SCALE` 1 and 2).

## Vim keys (evil)

The three `-evil` workloads switch the session to the Vim key stack (`editor/evil` on, the engine started, `(vim app
editing window)`) and back to VS Code's keys afterwards. They need evil, which a checkout does not ship: set
`DRGNX_MODAL_ELPA` to the package directory the modal tests use ([harness.md](harness.md), "Modal tests"); without it
`--perf` prints `perf: evil workloads skipped — set DRGNX_MODAL_ELPA` and judges the rest. They run last, because evil
cannot be unloaded from a session and the other workloads (and the memory figure) stay what they were without it.
`drgnx test --perf` passes the variable on to the session.

Their budgets are those of the stack without evil, except the Explorer's keys (p95 8 ms, the Explorer key budget of
`harness/drgnx-bench.el`). One more rule is reported beside them: **`typing-evil` input p95 may exceed `typing` input
p95 by at most 1 ms in the same run** (`drgnx-perf-run--relative-fails`), so evil's cost shows even when both stay
under 16 ms.

First measurements (2026-10-18, a busy machine: load 3-5, so every number is high; the budgets above are PROVISIONAL
until a quiet-machine run pins them). Worst of 5 runs (each already the median of three): `typing-evil` p95 13.0 /
max 19.9 ms, `motions-evil` 9.6 / 11.5 ms, `explorer-evil` 6.4 / 6.4 ms. Next to them `typing` measured 12.6-14.1 ms p95
in the same runs, and `typing-evil` minus `typing` was between -1.1 and -0.1 ms: evil added nothing measurable.

To measure only some workloads (the run is GUI-heavy), name them:

```sh
DRGNX_MODAL_ELPA=… DRGNX_PERF_WORKLOADS='typing typing-evil' bin/drgnx test --perf
```

Only the budgets of the workloads that ran are judged, and such a run is not written to the history. Without the
filter every budget is judged: a budget whose workload did not run is reported as "not measured" (the one exception:
the three `-evil` rows when `DRGNX_MODAL_ELPA` is unset). Naming `typing-evil` without `typing` skips the 1 ms rule
and the run says so; a filter that is not a valid regexp, or matches no workload, stops the run with a message.

## The breakpoint column's margin

The breakpoint column is a margin column of its own (`drgnx-margins-claim 'debug`, order 0), beside hunks' (order 2),
not a share of it. So `debug-gutter-scroll` is judged against `debug-gutter-baseline`, a scroll with hunks' column and
an empty breakpoint column claimed: the cost of the column's contents, not of a wider margin. Measured facts
(2026-11-12, pinned runs on the desktop's perf island, p50 of 60 keys, three runs):

| row | input p50 | alloc p50 |
|---|---|---|
| code-scrolling (no margin) | 4.1–4.2 ms | 3608 |
| debug-gutter-baseline (margin claimed, empty) | 4.1–4.2 ms | 3608 |
| debug-gutter-scroll (300 marks, hover pool) | 4.4 ms | 3708 |

- Claiming the margin costs nothing measurable on this machine. On the laptop's island (a scroll frame of ~9 ms) an
  earlier measurement put it at 0.4–0.5 ms; profiles showed no Lisp frames, only more time in `redisplay_internal`
  (the margin's glyph rows). It is inside the frame budget; nobody owns a margin fix.
- The hover pool (a dot string on each shown line without a mark, so a hover can show it) cost ~1 ms a frame on the
  laptop when it moved with each scroll: ~50 margin strings drawn again, and inheriting `drgnx-ui-text` (the UI font)
  in the dot allocated ~4.9k objects a frame. A scrolled window now drops its dots and lays them again once it has
  rested 0.1 s (`drgnx-debug-gutter--settle`): unseen at rest anyway.
- What is left, 0.2–0.3 ms (5–7 %), is the marks themselves on the shown lines, and it is accepted.
- The rule is the larger of 1.05× the baseline and the baseline + 0.3 ms. Times come in 0.1 ms steps and the frame is
  ~4.2 ms, so 5 % (0.2 ms) is two steps: a pure ratio there measures noise (the three runs above read 5 %, 5 % and
  7 % for the same build). On a slower machine (a ~9 ms frame) the ratio is the larger and rules.

## The overview ruler

`debug-ruler-scroll` is judged against `debug-ruler-baseline`, which differs from it only by the ruler. It used to be
judged against `debug-gutter-baseline`, which counted two costs that are not the ruler's (2026-11-13, pinned runs on
the desktop's perf island, p50 of 60 keys, two runs):

| row | input p50 |
|---|---|
| debug-gutter-baseline | 4.3, 4.3 ms |
| the same, narrowed to 10,000 lines | 4.4, 4.5 ms |
| narrowed, the column's 200 marks on, no ruler (now debug-ruler-baseline) | 4.6, 4.5 ms |
| debug-ruler-scroll | 4.6, 4.7 ms |

- Narrowing alone costs 0.1–0.2 ms a scroll, and the column's marks another 0.1–0.2 ms (judged by their own row,
  debug-gutter-scroll). The ruler itself costs 0.0–0.2 ms.
- A profile shows the difference only in `redisplay_internal`; no Lisp of the column or the ruler is sampled. The
  hover pool's settle timer plays no part: with it held off the row reads the same.
- Against its own baseline (three pinned runs): debug-ruler-baseline 4.4, 4.4, 4.4 ms and debug-ruler-scroll 4.7, 4.5,
  4.6 ms, so the ruler adds 0.1–0.3 ms, inside the rule. Nidhogg's `nhwl_ruler_add` lays the band and one bar a mark
  at each publish; it is left as it is.

## The debug rows' breakpoints

Every row of the debug setup (`drgnx-perf-run--debug-setup-form`) starts with an empty breakpoint store, and a row that
needs breakpoints sets its own in `:each`. The store used to carry over from one row to the next, so debug-inline drew
whatever the row before it left: 1.8–1.9 ms p95 when it ran first in a session, 2.2–2.4 ms after the ruler rows (their
200 breakpoints, the column and the ruler), while a step that changes nothing read 1.3 ms either way (2026-11-13).

## Budgets

`test/perf/budgets.eld`: entries `(WORKLOAD PATH LIMIT &rest PLIST)`; `:emacs MAJOR` limits an entry to that Emacs
major version (for a budget that differs between versions; none exist now that 31.1 is the only target).

**Gated** (`drgnx-perf-gated-metrics`: `:alloc :cpu_ms :rows :processes :rss_kb`) - what the load on the machine does
not move. A broken one fails the run (`drgnx-perf-verdict`; `--perf` exits 1):

| Path | Limit | Seeded as |
|---|---|---|
| `(:alloc :p50)` | objects allocated per command | measured x 1.25, rounded up |
| `(:cpu_ms :p50)` (typing, typing-with-ghost, remote-typing) | a normal key: 8-12 ms. These rows and the p90 ones were 30 and 350-420 ms while one key in ten cost 100-200 ms (the fixture's open list and a Nidhogg redisplay, both fixed); seeded again 2026-11-05, so a key spike fails the run | the measured p50 with the same headroom |
| `(:cpu_ms :p90)` | CPU ms per command, times `DRGNX_PERF_CPU_FACTOR` (default 1; 2 on hosted runners) | the container's p90 x 2 |
| `(:rows)` | rows drawn during the run, exact | measured |
| `(:processes)`, `(:rss_kb)` | as before | the design |

**Reported** (every other path: `:input`, `:redisplay`, `:frame`, `:server_ms`, `:modules_ms`, `:draw_ms`,
`:slice_ms`, the GC numbers): wall clock. The run prints `report ...` lines with the value and the budget and does not
judge them; the paired A/B run at n >= 100 does. The numbers the design fixed - keystroke and scroll p95 < 16 ms, max
50 ms, a GC pause p95 < 50 ms, a new frame p95 < 500 ms, a daemon's server ready < 1 s, modules < 1.8 s, redisplay p95
16 ms - stay in the file as the targets those reports are read against; a p95 or p99 of fewer than 100 samples is shown
as `- (n=N, under 100: not judged)`.

**Seeding.** `:alloc` and `:rows` come from the Emacs 31.1 container (the GUI image; `bin/drgnx test --container`
has no `--perf` yet, so the tier runs by hand: `podman run --memory 4g --memory-swap 4g --security-opt
seccomp=unconfined --security-opt label=disable -v CHECKOUT:/src:ro -v OUT:/out -e DRGNX_PERF_RESULTS=/out/r.json -w
/src drgnx-test-gui:f45 bin/drgnx test --perf`), twice: allocation and rows must agree
between the runs. The checkout is not built there, so the figures are those of code loaded from source; compiled
code allocates less, so a built checkout stays under them. A workload that could not run in the container has no
gated rows yet and is named, with the reason, in `drgnx-perf-run-unseeded` (a test checks both ways).
In a container the lab names the workloads that error there (`drgnx-perf-run-container-skipped`: the Live view, for want of the websocket package in the image) and leaves them out, so the CI perf job does not fail on them; on a host they run. The terminal workloads run in the container (they need `DRGNX_RATATOSKR_BIN`, a test-hooks build with the terminal worker beside it). With `DRGNX_USER_ELPA` naming a directory that holds a `websocket-VERSION` package, `bin/drgnx test --container --perf` mounts it read-only and the Live view runs too. `transcript-replay` (the synthetic day's stream, below) runs in the container too, with no agent or hub.

**Raising a budget** is a change of its own: edit `budgets.eld` in the same commit as the code that needs it, with the
reason in a comment on the row. A budget is raised for a measured, explained increase, never to make a run pass.

**History.** `perf-history.jsonl` (the harness state root) gets one line per run in which every workload ran, with its
commit. After a run, `drgnx-perf-regressions` prints the metrics whose `(:alloc :p50)` or `(:cpu_ms :p50)` is more than
15% worse than the median of the last five runs and worse by more than a floor: the larger of 8 conses (0.5 ms of CPU)
and twice the metric's spread (max - min) over those five runs. It is a local report (`regression (reported, local
history)`), never a failure: CI has no history and gates on the budgets. The new-frame path from a daemon
(`emacsclient -c`) is judged by the scenario `frame-from-daemon-fast` ([scenarios.md](scenarios.md)).

## Load, the wall clock and the calibration

A busy machine used to refuse the run (exit 3) because wall-clock numbers rose with the load: next to other test
runs, scrolling p95 went from 11.6 to 17.6 ms on the same commit. Nothing refuses now. `--perf` exits 0 or 1, and
what it can judge on any machine is what load does not move (allocation, CPU, rows). Wall clock is **reported**
with its sample count, and every workload carries a **calibration** (`drgnx-perf-calibrate`): a fixed byte-compiled
loop of 2,000,000 iterations timed on the wall clock and on the process's CPU clock. Alone on a core they agree;
`:loaded` is t when wall / CPU > 1.3, and the run prints `(loaded)` after that workload's wall numbers. The history
line still records the highest load average seen (`load`). A wall-clock judgement is made by the paired A/B run at
n >= 100, not by one run.

## Allocation that follows the wall clock (`replace-typing`, removed)

`replace-typing` (the Search view's old path, removed with it in plan sja-complete S2) typed while 10k matches stream into a view, and the view draws its rows in time-boxed slices that run
between the keys. A slower machine therefore runs more slices inside each of the 22 commands, and the per-command
allocation grows with the command's wall time: in the Emacs 31.1 GUI container on the same tree, input p50 19 / 37 ms gave
`:alloc :p50` 12732 / 15755, CI's slower runner (input p50 51 ms) gave 33072 against a seed run of 25252 (budget 31565).
An A/B run against the seed commit (047955be, host, n=176 per side) found 8074 against 8379 objects: no code change in
the allocation. So the budget follows the larger of the two CI-image measurements, 33072 x 1.25 = 41340, and not a
local machine's number; the other allocation rows, whose commands do not wait on a stream, agree to a few percent between
machines and keep their seeds. A row of this kind that moves again is judged by `--ab` first, not by re-seeding.

The keys also used to arrive in bursts. The harness types onto `unread-command-events`, and while the view's slices and
the search's parse ran as zero-delay timer chains, Emacs's wait for input ran them back to back and never returned to
read those keys (it leaves its timers for keyboard input only): up to ten keys queued, then ran with no redisplay
between them, and each key's 0 s probe timer ran inside the previous one's `redisplay`, so its latency counted every
redisplay after its own. With Glitnir (the compositor) on, 178 of 198 keys came in such bursts (input p50 58 ms, keys
alone 7.8 ms) against 101 of 198 off (21.6 / 16.2 ms): the A/B judged that "regressed" by +27.8 ms, an artefact of the
timing. Both chains now yield to pending input (`drgnx-timer-chain-delay`, core.md "A chain yields to input"): 192 of
198 keys alone on (a traced run), and the A/B judges the median improved, -19.6 ms [-26.8, -11.3] (input p50 7.3
on against 21.2 ms off, 2880x1800 at scale 2, n=176/172).

## Waiting for a view inside a workload (`drgnx-perf--replace-idle`)

A workload step that waits for a view to finish drawing (`drgnx-perf--replace-idle`: the arm, the measure and the
check of the replace workloads) polls with `(accept-process-output nil 0)` while a timer is due and 50 ms otherwise,
and signals an error if the view still has work after 100 s. One `accept-process-output` runs one link of a chain of
zero-delay timers however long it waits ([core.md](core.md), "Waits"), so a plain 50 ms poll gave the Search view one
4 ms slice per poll. The wait then gave up at its deadline with rows left, and the command loop finished them: it
runs a zero-delay chain link after link, with a redisplay between, and reads no socket until the chain ends. The
harness's next call (`drgnx-uitest-api-measure-begin`) got no answer in 20 s (CI run of 83e460be; locally at
`--cpus 2`: the arm's 30 s wait left 1,400 of 10,100 rows, the second repeat's left about 11,000 row changes). A view step
must not return while the view is busy, and `drgnx-ui-call`'s "no answer" error names the form it sent.

## Judging wall clock: `--perf --ab REF`

```sh
DRGNX_PERF_WORKLOADS=typing bin/drgnx test --perf --ab main [--n 100]
```

Wall clock is judged by interleaving two trees, so no quiet machine is needed. REF is exported with `git archive`
(a plain directory under `$DRGNX_RUN_TMP`, not a worktree), both trees are built (`bin/drgnx build`), and each gets a
session: the work tree's own, and one whose `init/`, `core/`, `wb/` and `modules/` come from REF
(`drgnx-ui-session-repo`; the harness and the probes are always the work tree's). Per workload: setup in both, one
discarded warm-up run per side, then runs A, B, A, B, ... until each side has at least N (default 100) per-command wall
samples and two runs. A calibration runs in both sessions before and after; one loaded calibration means the
workload is not judged. The command takes the host for itself (the exclusive lease); if it waits ten minutes without
getting it, it runs plain `--perf` on the work tree and prints `wall clock not judged: host busy`.

The verdict is a seeded bootstrap (2000 resamples, its own generator): the median of the work tree minus the median
of REF, with a 95% interval. The threshold is T = max(1 ms, 10% of REF's median). **regressed**: the whole
interval is above T. **no-regression**: all of it is at or below T. **inconclusive**: T is inside it. The
report also prints both sides' n, p50, p90, p95, allocation, CPU and rows, and judges the work tree's absolute wall
budgets (`(:input :p95)` and `:max`) at n >= 100. A workload that errors on REF (it did not exist there), or that
has no per-command samples (frames, startup, memory), is reported "not comparable".

Exit: 0 judged, no regression, budgets hold; 1 regressed or a wall budget fails; 3 not judged (a loaded calibration,
a busy host, an inconclusive interval). `DRGNX_PERF_RESULTS` gets the verdicts and both sides' stats.

**p95 and probe verdicts.** The median verdict above cannot see a tail that moves while the median stays, and the
gate is "at most +1 ms **p95**". `drgnx-perf-bootstrap-rounds` and `drgnx-perf-ab-verdict` therefore take
`:stat p95`: the same pairs of rounds are resampled with replacement, each side's samples of the drawn pairs are pooled
and the statistic is the nearest-rank p95 of the work tree minus that of REF (`:diff` is the same over all samples).
`:threshold` overrides T. A verdict `improved` (the whole interval below 0) also counts as no regression. The
`:compose` rows are wall clock too (reported by `--perf`, never gated), so a probe value gets its own verdict,
`drgnx-perf-ab-probe-verdict ROUNDS PATH`: each round carries both sides' run results, the statistic per round is the
value at PATH (e.g. `(:compose :draw-ms :p95)`) of the work tree minus REF's, pairs and bootstrap as for the median,
T = max(1 ms, 10 % of REF's median value); `not comparable` when a side lacks the number.

`--ab REF` still judges the median only and also prints the p95 verdict (T = 1 ms). `--ab-env` prints, per workload,
the median verdict, the p95 verdict at T = 1 ms and, when the runs carry it, the probe verdict on
`(:compose :draw-ms :p95)`; any of them `regressed` is exit 1, any `inconclusive` is exit 3, and an A/A that fails
(see "One A/A per A/B invocation") is exit 4. It also judges the judged
side's `:compose` budget rows (the median of the value over its rounds) at n >= 100, n being `(:compose :count)` summed
over its rounds.

**Fresh builds and the eln cache (PERF-ELN-1).** A tree that was just built has no native-compiled files yet: its
session compiles them in the background while it runs, and the first runs cost several times more. Both sessions
therefore wait until their native compilation has drained, and both run a discarded warm-up before the samples; the
report prints each side's warm-up p50 next to the measured one. A plain `--perf` run waits too, before its first
workload: on a built tree `typing`, which runs first, measured the compilation (its calibration loop ran at 59 ms
against 13 ms in every later workload of the same session, and the watchdog's stacks show the compilation's loads). A checkout
that is not built (CI's perf job) compiles nothing, and the wait ends at once.

## Glitnir (the compositor): popups, the `compose` probe, A/B by environment

**The `compose` probe.** When `glitnir-stats` is bound, `drgnx-perf-begin` resets it and `drgnx-perf-end` stores its
plist under `:compose` (`(:compose :compose-ms :p95)`, `(:compose :draw-ms :p95)`, `(:compose :painted-px)`,
`(:compose :count)`, ...), median-reduced over the three runs like every other number. On a build without Glitnir, or
when the stats are nil (an inactive root), there is no `:compose` row and nothing fails.

**Key to present.** `:input` ends at the redisplay after the command, but the picture reaches the compositor at the
frame clock's after-paint, which may come later, and when it comes differs between Glitnir on and off. On a build
whose `glitnir--last-paint` has `:present-ns` (that after-paint's time), each command also records the time from its
start to the first after-paint that sent a paint, waiting for it (100 ms at most) after the command's own numbers are
taken; a run stores them as `:present` (stats, as for `:input`), on both sides of an A/B. The wait is a responsive
one (`sit-for`, the watchdog's idle wait) and ends when input comes: a command that changed nothing on the screen has
no paint to come, and a busy wait (`accept-process-output`) held the next key and kept the main thread out of its idle
wait (work-nav, 2026-11-12: 186 of its 300 keys painted nothing, and 59 such waits back to back read as one 6 s stall
in the lab's own wait). `:present_cut` counts the commands whose wait the next input ended with no paint. The A/B prints them as
`key to present (ms, REF/tree): p50 …/… p90 …/…` under each judged workload: reported, not judged.

`DRGNX_PERF_GLITNIR=on|off`
sets `glitnir-enable` in the session when recording begins (any other value leaves it alone); `drgnx test --perf`
passes it on to the session.

**The P1 workloads.** `popup-typing` (corfu open, 200+ characters), `popup-churn` (a posframe shown, moved and
hidden 200 times on `<f7>`, a key no profile claims; the hides are measured), `scroll-under-popup` (an eldoc-box at point, 60 `<next>` then 60
`<prior>`: 120 samples, above the 100 that make p95 non-null) and `scroll-full-window` (one window filling the frame,
`<down>` 300 times (C-n is File > New)). The first three need the pinned child-frame packages: set `DRGNX_CHILDFRAME_ELPA`
([harness.md](harness.md), "Child-frame packages"); without it `--perf` prints `perf: popup workloads skipped` and
runs the rest (`scroll-full-window` needs no package).

**Glitnir A/B.**

```sh
DRGNX_PERF_WORKLOADS=popup-typing bin/drgnx test --perf --ab-env DRGNX_PERF_GLITNIR=on,off
```

`--ab-env VAR=JUDGED,REF` is the interleaved A/B of the section above on **one** tree: two sessions, no export and
one build. The first value is the **judged** side (the tool's "work tree" role), the second the **reference**, so
"regressed" means the judged value (Glitnir on) is slower. Without the comma it is a usage error (exit 2). Only
`DRGNX_PERF_GLITNIR` can be set this way. **Do not pass `--n`** in a gate run: the default (at least 100 per-command
samples a side) is what makes p95 non-null; `--n` only exists to shorten a trial run. Verdicts, exit codes and the
lease are those of `--ab`.

**The P1 budget rows** (spec §9.2, `test/perf/budgets.eld`). `popup-typing`, `popup-churn` and `scroll-under-popup`
each have `(:compose :compose-ms :p95)` 2 ms, `(:compose :compose-ms :max)` 8 ms and `(:input :p95)` 16 ms, judged on
the Glitnir-on side of the A/B above; `scroll-full-window` is measured only. A row may carry `:known ID :fails-above
CEILING`: a known failure whose value above the row's limit is printed as `KNOWN … (ID; fails above CEILING)` and
fails the run only above CEILING. The `popup-typing` and `popup-churn` compose p95 rows are known that way,
GL-POPUP-CHURN-FULL-1 (GTK repaints the whole root when a child frame maps or unmaps, until MP-3's widget-less child
frames), with spike (i)'s 4.42 ms as the ceiling. A row may instead carry `:known ID :fails-above-row (ROW PATH) :by
B`: its ceiling is ROW's value at PATH in the same A/B, on the judged side, plus B (ROW must run earlier in the run; a
ROW not measured in it fails the row). The `scroll-under-popup` compose p95 row is known that way, GL-SCROLL-PAGE-COPY-1,
failing only above `scrolling`'s compose p95 + 1 ms: each `<next>`/`<prior>` repaints about 93 % of the root (4.8 M
of 5.18 M device px at 2880×1800 scale 2), whose copy is 2.4–2.6 ms with or without the popup (per key 2.37 ms in
`scrolling`, 2.61 ms under the eldoc-box: the popup adds 0.24 ms). The presenting thread, where a scroll is a
layer-offset change (spec §9.2), removes it. The A/B's two sessions serve every workload, so it starts them with
`DRGNX_UI_MAX_RUNTIME` = `drgnx-perf-ab-session-runtime` (4 h) unless that is set: a full tier at 2880×1800 outlived
the default 30 min and lost both sessions mid-run ("can't find socket"). The run that judges them, on the Glitnir
build at 2880×1800 scale 2:

```sh
DRGNX_UI_SIZE=2880x1800 DRGNX_UI_SCALE=2 bin/drgnx test --perf --ab-env DRGNX_PERF_GLITNIR=on,off < /dev/null
```

## The audit's per-command hook time

`--audit` times every function on the busy hooks (`drgnx-perf-busy-hooks`, `window-state-change-functions` among
them). Besides the per-function rows (judged on `:p90`, 2 ms) it records, per command, the summed time of the audited
hook functions and of the timers that ran from that command's start to the next command's: `:hooks` per workload,
judged on its `:p90` against `drgnx-perf-run-hook-command-budget` (1.5 ms: twice the larger of the p90s measured on
2026-10-20, `typing` 0.46 and `explorer` 0.67 ms; the plan's starting value was 4). The probe's own timer, which holds the
redisplay, is left out. Process filters are not timed yet.

PERF-HOOKS-2: CI's perf job runs `--perf`, not `--audit`, so it does not enforce the `:hooks` budget; it is enforced
only in a local audit, and stays gated off in CI until it is measured on every seeded workload.

## A given Nidhogg, in a container

```sh
DRGNX_CONTAINER_NIDHOGG=/path/to/unpacked/nidhogg DRGNX_PERF_WORKLOADS=popup-typing \
  bin/drgnx test --container --perf --ab-env VAR=JUDGED,REF
DRGNX_CONTAINER_NIDHOGG=/path/to/unpacked/nidhogg bin/drgnx test --container --soak 30
```

The container runs the Nidhogg at `DRGNX_CONTAINER_NIDHOGG` (an unpacked build; see [harness.md](harness.md)) instead of
the image's, so a build under test is measured without touching the host. `--soak [MIN]` is the soak of the section above in
the GUI image, memory-capped like `--ui`; `--ab-env` is the interleaved A/B of the Glitnir section. Both compile the
tree first (a plain `--perf` run only when a file has no `.elc` as new as it: a fresh clone, a synced copy; a run of
sources measures the interpreter, and `panel-replay`'s mirror fell behind its own stream), so under podman the
checkout is mounted as an overlay, `/src:O`: the `.elc` files go to a layer the run throws away; other runtimes keep
it read-only, where that build fails. The A/B's two sessions run side by side, so
`--ab-env` gets two sessions' memory, `--memory 6g` (a plain `--perf` run 3g; `DRGNX_TEST_GUI_MEMORY` overrides both):
at 3g the OOM killer took one session in every `compile-flood` A/B (each peaks near 1.8 GB), and the run failed with
"Connection refused" or "End of file during parsing". Name the workloads
(`DRGNX_PERF_WORKLOADS`) for any A/B: the lab's other workloads need not suit the Nidhogg you mount.

## The synthetic day

```sh
DRGNX_CONTAINER_NIDHOGG=/path/to/unpacked/nidhogg bin/drgnx test --container --day 30
```

A long, mixed, deterministic session the container can run: for soaks and cost checks of a build (the stall
watchdog's gate) and for a rerun on a pinned release. Every input is pinned under `test/fixtures/day/`
(`drgnx-perf-day-composition` hashes them with the seed and the workload list into the 12-hex `:composition` that labels
every line, with the machine: `(:synthetic t :composition SHA :machine HOST)`).

- **Build-up**, once: the project's files and two Org trees open; eglot starts on the project against
  `test/fixtures/lsp-replay.el` (a batch Emacs on stdio that answers each request from the recorded exchange
  `lsp-exchange.eld`: no network, no language server; it reads its stdin through `/proc/PID/fd/0` on Linux, and on
  any POSIX system through the FIFO of `test/fixtures/mock-acp-stdin.sh` when started under it); `vc-git` reads the status and the log of the fixture repository
  (made in a temporary directory, two commits at fixed dates and an uncommitted change); two transcript replays
  (headless sessions fed from `transcript.eld`) start. Each step prints its time, RSS and live Lisp heap.
- **Steady**, until MIN minutes (default 30) have passed: rounds of `drgnx-perf-day-workloads` (`typing`, `scrolling`,
  `tabs`, `explorer`, `code-scrolling`, `diff-scrolling`, `window-switch`; the Search workloads need a hub), their order shuffled per round from the fixed seed. After each round: RSS and the live heap
  (`drgnx-perf-heap-mb`, after a collection), and the number of collections. With the watchdog on, the day also reads its cumulative counters
  (never reset) at the start, after build-up and after each round, and prints per phase and per round: the monitor's CPU
  as a percent of the wall, the drain's p95 and largest bucket, missed against samples, and the stalls with felt and
  the most frequent signatures. The closing line says whether `drgnx-watchdog-mode` is on and whether the preloaded
  Lisp is natively compiled. Each workload's own stalls and `:watchdog` numbers are kept per round in the results
  JSON (`:workload_watchdog`), with the interval's numbers under `:watchdog`.
- **Rules** (`drgnx-perf-day-verdict`): RSS grows at most 20 % from the first steady round to the last, and no
  workload fails. There is **no 400 MB rule** (that is the soak's); a day is not compared with a user's numbers (a user's
  RSS is not the Lisp heap, the number of collections follows their consing, pauses differ by machine).
- **Not in it:** the workloads that need websocket, evil, popups, a mock agent or the repository's own index; real
  language servers and agents; Magit (the built-in `vc-git` stands in).
- **Container memory:** `DRGNX_TEST_DAY_MEMORY` (default 6g, a desktop size; set 4g or less on a laptop), swap equal. The
  host name in the label is `DRGNX_PERF_MACHINE`, which `--container` sets to the host's.
- **Results:** `DRGNX_PERF_RESULTS` gets the composition, the phases' start and end times (to slice another log by
  phase), the build-up steps, the rounds and any errors as JSON.

## In CI

The `perf` job of `gui.yml` runs `bin/drgnx test --container --perf` on every push to `main` or `ci/*` with
`DRGNX_PERF_CPU_FACTOR=2` and writes `perf-results.json`, uploaded as the `perf-results` artifact (also when the run
fails). It gates on the budgets, not on history, and not on wall clock (the runner's clock is not the budgets' machine).

## Where things stood (2026-10-17, this machine)

| | before tuning | after |
|---|---|---|
| typing p95 / max | 2.2 / 22.8 ms | 3.5 / 20.5 ms |
| typing GC | 28 collections, 595 ms | 1 collection, 33 ms |
| scrolling p95 / max | 7.9 / 25.1 ms | 7.8 / 8.8 ms |
| frames p95 | 94 ms | 66 ms |
| redisplay p95 | 7.0 ms | 6.6 ms |
| daemon server ready | — | 206 ms (modules 24 ms) |
| RSS | 147 MB | 218 MB |
| key resolution (startup) | 82 ms | 20 ms |

## The terminal before drgnx's own (eat, deleted), 2026-10-18

Measured on this machine at load 2.5–5 (other builds ran; each figure is the workload's median of three repeats, over
several runs, range shown):

| | input p50 | input p95 | input max | GC while typing |
|---|---|---|---|---|
| terminal-typing (`cat` echoing) | 1.3–1.8 ms | 3.5–4.9 ms | 4.0–12.5 ms | none |
| terminal-output (`seq 1 2000` in a loop, in the panel) | 1.8–2.7 ms | 4.1–6.0 ms | 23–68 ms | 9–10 collections, ~46 ms each, ~460 ms in all |

The numbers above were measured with eat, the terminal backend before drgnx's own, which is deleted. The terminal workloads now drive drgnx's terminal (on Ghostty's
engine, a worker per terminal behind the hub); its rows below are judged at the combined gate pass on the desktop island.

## drgnx's terminal (the Ghostty engine), 2026-11-08

The design's targets (§8), in `budgets.eld`: `terminal-echo` input p95 8 ms and max 16 ms with 30 agents streaming and
a flood in a second terminal; `terminal-output` input max 16 ms; `cat` of 10 MB and 100 MB
at ≤ 2 MB/s of Emacs allocation, `draw_kb` p50 ≤ 40 kB, draw slices ≤ 4 ms, and 10 MB on screen in ≤ 250 ms;
`terminal-backfill` slices ≤ 4 ms. terminal-typing keeps p95 7 and max 13; its allocation per key and the full 10k
terminal's heap are recorded first, then gated. If `terminal-echo` misses only because the key or the patch queued
behind other hub traffic, that is recorded: a direct Emacs-to-worker socket is then a follow-up for the user.

One smoke run in the GUI container on the desktop (a busy builder, one repeat; reported, not judged):

| workload | what it showed |
|---|---|
| terminal-typing | input p95 0.9 ms, max 0.9 ms |
| terminal-output | input p95 4.0 ms, max 5.1 ms |
| terminal-output-10mb | 152 ms to the mark; 1.3 MB/s allocated; draw p50 5.3 kB, slice max 0.1 ms |
| terminal-output-100mb | 0.4 MB/s; draw p50 5.7 kB, slice max 0.1 ms |
| terminal-echo | echo p95 1.7 ms, max 4.1 ms (input p90 0.7 ms) |
| terminal-echo-idle | input max 0.7 ms |
| terminal-backfill | slice max 2.9 ms (3.4 and 4.2 in two earlier runs) |

A flood draws the screen only (the rows that scrolled past fill in once it pauses), so its slices stay near 0.1 ms.
`:echo_ms` ends at the draw that shows the echo, before the redisplay that follows it.

Budgets (`test/perf/budgets.eld`): terminal-typing p95 7 ms, max 13 ms; terminal-output p95 6 ms, max 50 ms (provisional, below). Typing into
a terminal costs about what typing into a file does.


## Tuning (and why)

- **GC.** One owner, `core/drgnx-gc.el`. Emacs' default threshold (800 kB) collected 28 times in 186 keystrokes.
  drgnx raises it to 512 MB while starting (early-init; set back after startup even if drgnx fails to start), then
  uses 64 MB (`drgnx-gc-cons-threshold`). A threshold your own init set (no longer early-init's) is kept.
  - **The idle collection** is the timer layer's key `gc-idle` (`drgnx-gc-idle-seconds`, 1 s; started again by a
    second setup, never doubled), owner `:core`, so it is covered by the timer lint like every other timer. A
    collection at the threshold takes about 45 ms and lands on whatever key allocates past it, so the idle one takes
    it in a pause in typing instead: one second without input, when at least half the threshold
    (`drgnx-gc-idle-share`) was allocated since the last collection (`drgnx-gc--consed` minus `drgnx-gc--base`, which
    `drgnx-gc--note` on `post-gc-hook` sets): an idle Emacs that allocated nothing stays still. It collects at most
    once per pause (`drgnx-gc--idle-pause`), never with input pending, and never in a batch Emacs or a daemon no
    client is connected to (`drgnx-gc--someone-waits-p`). It was 8 s and a quarter, which a typist rarely gave it. `drgnx-gc-mode` (on after `drgnx-gc-setup`) owns that hook function, so it is
    one function, removed when the mode turns off.
  - **The heap goes back to the system at idle:** a collection hands what it frees back to malloc, which keeps it,
    so after the perf lab's `ts-open` (six 1 and 2 MB tree-sitter files) Emacs stayed at ~845 MB resident with a
    small live heap (`malloc-trim` gave back ~650 MB). The idle collection's timer therefore trims the heap
    (`malloc-trim`, glibc builds) once in the first pause after any collection, its own or an earlier one
    (`drgnx-gc--trimmed` holds `gcs-done` at the last trim), never with input pending.
  - **A gap collection for producers:** `(drgnx-gc-gap)` collects, and returns t, when `drgnx-gc-gap-quiet` (0.02 s,
    nil: never) has passed without input, no input is pending and at least `drgnx-gc-gap-share` (85%) of the
    threshold was allocated since the last collection. A producer that finished a burst of work calls it instead
    of waiting for the threshold to be hit in the middle of the next keystroke.
  - **gcmh:** `drgnx-gc-mode` watches `gcmh-mode`. Turned on, gcmh does the threshold and the idle collection and
    `gc-idle` is cancelled; turned off, drgnx's threshold, `gc-cons-percentage` 0.1 and `gc-idle` are back
    (gcmh's own mode function sets its low threshold after the watcher ran, so `gcmh-mode-off-hook` restores
    them too). A `let` of `gcmh-mode` changes nothing.
  - **Batch Emacs** (workers): `drgnx-gc-batch-setup` sets 32 MB (`drgnx-gc-batch-threshold`) and
    `gc-cons-percentage` 0.2. It is the first form of a worker's batch entry; short CLI
    commands keep Emacs's defaults.
  - **Harness sessions** of the minimal configuration run at the same settings (`drgnx-ui-gc-early` and
    `drgnx-ui-gc-setup` in `harness/init/prelude.el`); a session of an external configuration brings its own.
  - **The origin of a collection:** `drgnx-gc--idle` binds `nidhogg-watchdog-gc-origin` to `idle` around its
    `garbage-collect`, `drgnx-gc-gap` to `gap`, the heap audit to `audit`; nil reads as `auto`. The GC census
    (below) records it.
- **The Outline** keeps no imenu markers: each refresh turns them into integer positions and releases them, since a
  marker in the source buffer costs every edit of that buffer until a collection frees it. Its rows are patched by key
  (an edit that moves definitions redraws none). Wall numbers: perf deferred.
- **Key resolution** at startup checked every pair of bindings for prefixes and re-parsed keys each time; it now
  caches parsed keys and compares only keys in one keymap with the same first event.
- **Harness sessions** share one native-code cache per state root, so advice trampolines (the no-prompt guard
  advises built-in functions) are compiled once, not on every session start (~150 ms each).

## GC census

The first measure of the stall watchdog (V2 engine item A): what every garbage collection costs in a real session,
before anything is changed. `core/drgnx-gc-census.el`, off by default.

- **Turning it on:** `(:gc-census t)` in `speed.eld` (the config folder, read at every start; `drgnx-gc-setup` starts
  it), or `M-x drgnx-gc-census-mode` for this session. **Help → GC Census** (`gc-census`) shows the report, with a
  Copy button.
- **The hook records only.** `drgnx-gc-census--note`, called by the GC owner's `post-gc-hook` function
  (`drgnx-gc--note`; only `core/drgnx-gc.el` touches the hook), fills one slot of a 64-slot ring that was made
  when the mode started: the pause (the change in `gc-elapsed` since the last note; Emacs adds the collection's time
  before it runs the hook), the origin, `felt`, `gcs-done`, the time, `(garbage-collect-heapsize)` and the threshold.
  It does no file I/O, no `process-attributes` and no message, and never calls `input-pending-p` (on pgtk that can
  dispatch GLib events inside the collection's span). It allocates the heap-size list and two floats, nothing else
  (`drgnx-gc-census/hook-does-no-io` measures it with `memory-use-counts`). A full ring counts the collection as
  dropped (shown in the report).
- **`felt` is coarse here:** t when the collection ran inside a command or a timer, not at idle
  (`current-idle-time` is nil). The watchdog's C GC row replaces it with "input arrived in its span, or its span ran a
  command".
- **The writer** is the idle timer `gc-census` (1 s, once per pause, owner `:core`). It writes each entry as a
  collection line, the watchdog's log format, to `$XDG_STATE_HOME/drgnx/watchdog/YYYY-MM-DD.jsonl` through
  `drgnx-file-append-line`:
  `{"v":1,"type":"gc","at":"…","pid":…,"pause_ms":118.4,"origin":"auto","felt":false,"gcs_done":4711,"heap":{"live_mb":…,"free_mb":…,"conses_mb":…,"strings_mb":…,"string_bytes_mb":…,"vectors_mb":…,"symbols_mb":…,"intervals_mb":…,"floats_mb":…,"buffers_mb":…},"rss_mb":2410,"threshold_mb":74.2}`.
  The heap is SIZE × USED per type in MiB (vector slots count with vectors; malloc's own `heap` entry is not the
  Lisp heap and is left out), `free_mb` is SIZE × FREE. `rss_mb` is read when the writer runs, not at the
  collection. `threshold_mb` is the threshold in effect: `gc-cons-threshold`, or `gc-cons-percentage` of the live heap
  when that is more. The watchdog's own lines add `span_wall_ms` and `span_nongc_ms`, which only C can know.
- **Day files older than 14 days** are deleted when the mode starts (by the date in the name).
- **One writer:** while `nidhogg-watchdog-mode` is on, the hook and the writer do nothing; the watchdog's GC row writes
  the same lines.
- **The report** (`(drgnx-gc-census-report :days 7)`, the newest day files) gives per day the count, max, total
  seconds, the buckets `<4, <8, <16, <33, <50, <100, <250, <1000, ≥1000` ms with p50/p95/p99 estimated from them
  (linear inside a bucket, never above the max), the share by origin and the felt count; over all the days the same,
  the slope of pause against live heap (least squares, ms per 100 MB) with its point count, and the live heap by type
  after the last collection. The target it is read against: p95 ≤ 50 ms over 7 days with at least 20 collections, no
  collection ≥ 250 ms in a day.

## Where startup time goes

`DRGNX_STARTUP_TRACE=/tmp/trace.eld emacs --init-directory <checkout>/init` (one Emacs per file: harness sessions
pass the variable on, so concurrent ones would overwrite each other) writes, at the first frame: how long
each `require` took, the functions most often on the stack (a CPU profile), and when init ended. In a harness
session most of the time is not drgnx's: the harness's own minimal configuration starts in about a second (the
compositor, the first frame, fonts); drgnx's own init is ~220 ms in batch and ~200 ms to a daemon's server.

## The stalls probe (the stall watchdog)

On a Nidhogg with `nidhogg-watchdog` the perf lab reads the watchdog per workload. `drgnx-perf-begin` drains it
(`nidhogg-watchdog-drain-now`) and collects its records through `nidhogg-watchdog-record-functions`; `drgnx-perf-end`
drains again and reports `(:stalls N :stalls-lab N :stalls-felt N :stall-max-ms F :gc (:count N :max F :p95 F) :typing (:ge16 F :p95 F)
:watchdog (:missed N :spans N :samples N :monitor-cpu-ms F :drain-p95-ms F :drain-max-ms F))`. The watchdog's counters are
never reset: the probe snapshots them at the start and reports the difference (a reset would zero the totals the day reads
and the deltas of the watchdog's own summary lines). The difference comes from Nidhogg's `nidhogg-watchdog--stats-delta`
(which copes with a reset in between) and the drain p95 and largest bucket are read on Nidhogg's own drain edges
(1 2 4 8 16 33 50 100 ms; a forced `drain-now` is not in them); a build without these falls back to the C bucket edges. Each stall it keeps carries its wall time, felt, signature and culprit. `:stalls` is the counter's difference, not the number of records kept: the watchdog holds only its newest 32 records and the ring is not drained during a workload, so the records give `:stalls-felt`, `:stall-max-ms` and the stacks. `:stall-top` (in the results JSON) names the five
most frequent signatures with their count, longest wall time and culprit: where a workload's stalls come from, the
lab's own waits included. The lab's own waits are not the workload's stalls: a stall whose culprit is one of
`drgnx-perf-lab-waits` (a command's wait for its present, a workload's wait for its premise or for a draw), in its `process-wait`
phase, with less than the watchdog's threshold of its wall time anywhere else, goes to `:stalls-lab` and out of
`:stalls`, `:stalls-felt` and `:stall-max-ms` (so the `(:stalls) 0` rows judge the workload, never the lab). Only a
record can say a stall was the lab's: a stall the ring dropped stays in `:stalls`. `:typing :ge16` is the percent of
commands at 16 ms or more.
Without the feature the probe reports `:watchdog nil` and no stalls row is judged. The soak also prints `(:heap :live_mb
F)`, the live Lisp heap after its last collection (from `garbage-collect-heapsize`); reported, not gated.

**The switch.** `DRGNX_PERF_WATCHDOG` is applied when a recording starts (`drgnx-perf-begin`): unset or `default` runs
the watchdog at 100 ms (the shipped configuration), `on` at 1 ms (the stress case), a number at that many ms (`16`:
what the `stalls-ge16` rows mean), `off` leaves it off. A watchdog
already in that state is not restarted. On a system the watchdog does not run on (macOS: Nidhogg builds it but refuses
to start it) the switch does nothing, and nothing is put back. The switch is `drgnx-watchdog-mode`, so `off` also stops the doctor's record
hook and idle timer. `drgnx-perf-end` puts the watchdog back as it was before the recording (mode and threshold), so a
recording leaves nothing running; the synthetic day applies the switch itself as the session starts, before
build-up, and it stays for the whole day.

**Budgets.** `(W (:stalls) 0)`, `(W (:gc :max) 250)` and `(W (:gc :p95) 50)` for every input workload. They are
reported until seeded (`drgnx-perf-watchdog-gated`), as every new row is. The GC max is skipped when the workload
collected nothing, and the GC p95 is judged only over at least 20 collections; below that the tail is the maximum. A GC pause includes Lisp finalizers and the image-cache prune, so a
long pause is not always the collector's own marking.

**A/B.** Gated: `bin/drgnx test --perf --ab-env DRGNX_PERF_WATCHDOG=default,off` (the shipped watchdog against none).
Reported stress: `--ab-env DRGNX_PERF_WATCHDOG=on,off` (1 ms; not a gate).

Tests: `test/unit/perf-watchdog-test.el`.

## The workers probe (off-the-main-thread work)

On a Nidhogg with `nidhogg-workers` the lab measures the worker threads. Without the feature every row below reports
`:workers nil` and nothing fails.

**Advice on jsonrpc's reader keeps framing off.** Nidhogg's jsonrpc adoption stands back when `jsonrpc--process-filter`
or `jsonrpc--json-read` has advice, which includes drgnx's own. So the TRAMP timer guard (`lang/eglot`) is on
`nidhogg-workers-jsonrpc--batch` and on the filter of unframed connections only, the booster is not set up while
`nidhogg-workers-framing` is on, and eglot's events log is off (`eglot-events-buffer-config`, Show LSP Log turns it
on). A measurement of framing under drgnx's config compares the framed path only if none of these is undone
(`drgnx-lang/framing-engages-under-drgnx`).

**The switch.** `DRGNX_PERF_WORKERS` is read once per session, before any workload, and handed unchanged to
`(nidhogg-workers-apply SPEC)`: `default` (also unset), `on`, `off`, `inline`, or `+SW`/`-SW` items such as
`+nidhogg-workers-treesit+nidhogg-treesit-defer` (they have no commas, so `--ab-env` takes them). A step's gate is
`--ab-env DRGNX_PERF_WORKERS=+SW1+SW2,default`. Sessions and containers pass it on. The lab applies it with its
first call into a session, so a workload's `:setup` already runs under it: a connection is framed only if
`nidhogg-workers-framing` is on when it opens, and lsp-burst's servers open in its setup
(`drgnx-perf-workers/switch-applied-before-the-setup`). Each LSP row reports `:lsp :framed`, the connections Nidhogg
frames; a framing A/B whose framed arm shows 0 compared the unframed path twice.

**The probe.** `drgnx-perf-begin` resets `nidhogg-workers-stats`, `drgnx-perf-end` reports
`:workers (:phase-ms PLIST :wait-ms F :fallbacks N :deferrals PLIST)`: busy ms by phase (`worker-wait` as its total
and as `worker-wait-REASON` per reason; the A/B explains with them, see below; `treesit-with-waits` is `treesit`
(Nidhogg counts every synchronous parse there, the workers on or off) plus `treesit-wait`, the main thread's whole
tree-sitter time; `image-with-waits` is `image` plus the `display` and `image-pixels` waits, the main thread's whole
time for images, so a decode moved into a wait for `nh-img` does not count as gone; both are explain lines next to
input, cpu and stalls, not verdicts), the main thread's waits for a
worker (`treesit-wait` + `worker-wait`), jobs that ran inline, deferred work. The stalls probe adds `:stalls-ge16` and
`:stalls-ge100` (the watchdog resolves stalls at its threshold: 100 ms by default, so `-ge16` needs
`DRGNX_PERF_WATCHDOG=16`, the threshold the gates' A/Bs run with, or `on`).

**Workload keys.** `:complete-when FORM` is true once the work the actions started is done; the lab polls it every
10 ms while the session is idle (a repeating `drgnx-timer-*` timer, not an idle timer: that runs once per idle period,
and the lab's own calls do not end one) and records `:complete-ms`. Polling starts before the keys, so a form that is
already true then (an unedited buffer is coloured) must also count the work. The work can outlast the keys (a compile flood, the reparse after a
paste), so after the actions the lab waits for the form to hold (at most 60 s, `drgnx-perf-run-complete-wait`, the
session idle meanwhile) before it reads `:complete-ms`, the digest and the check; the input rows cover the keys only.
`:digest FORM` returns a string (buffer text plus the visible faces, filter-call arguments or the message sequence) kept
as `:digest`.

**Report-only rows.** A budget row `(W PATH LIMIT :report-only STEP)` never fails, and the report lists it as
`report`, until `DRGNX_PERF_LANDED` (comma separated) names STEP; the gate that lands a step adds it. From then on the
row is judged like any other, wall-clock paths included.

**The A/B verdict.** Besides the wall samples, p95 and the compose probe, each judged workload prints a verdict for
per-command input p50, p95, p99 and max, `:cpu_ms` p50 and p90, `:busy-ms` p50 and p95 (the main thread's busy time
per command: its latency plus the timers that ran after the screen showed it, up to the next command), `:timer-ms` p95
(the ms the timers took under each command; only the `:timers t` rows: `terminal-output`, `compile-flood`, `lsp-burst`,
`lsp-typing`), stalls of 16 and of 100 ms or more, `:complete-ms` and `lsp-burst`'s `:lsp :handler_ms :max` (the statistic over the rounds is the median of
the per-round differences; same rule: not worse unless the whole 95 % interval is above max (1 ms, 10 % of the REF
median)). A path a side does not report is left out. A workload whose `:digest` differs between the sides is
`regressed (digest)`. `--ab-env` counts all of these in the exit code (3 stays "inconclusive").

**Worker phases explain, they do not decide.** A phase's ms (`:workers :phase-ms`) gets no verdict: moving work to a
worker is meant to move time between phases, and the verdict is what the user feels (input, busy, timers, stalls). The
A/B prints an explain block under each workload with every phase's REF and tree value. What the lab does check is that
the phases add up in each arm (`drgnx-perf-ab-phase-sum`, printed on every A/B as `phase-sum ok` or `MISMATCH`): the
sum of the phases (`worker-wait-REASON` entries repeat `worker-wait` and are left out) must not exceed `(:busy-ms :sum)`
by more than 1 ms, else a phase counted time the main thread was not busy. The check works on the run's totals (the sum
of the per-command values). The change across the arms is only explained, never judged: every A/B prints
`explain busy changed by X ms, the phases' sum by Y ms` (`drgnx-perf-ab-phase-delta-line`). `:busy-ms` is a stand-in
(latency plus the timers after the screen showed the command), because Nidhogg reports no per-command main-thread busy
time, so run sums of it and of the phases are not comparable and a cross-arm rule failed by construction, even in an
A/A. No run carries a watchdog busy measure today; when one does, the explain line should prefer it, and a cross-arm
check can be judged again once Nidhogg reports a real per-command busy time.

**One A/A per A/B invocation.** With `--ab-env` the first selected workload runs against itself once, before any A/B
round (`--aa`, the default; `--no-aa` skips it, for debugging): the same session on the REF side, the same rounds, the
same verdicts, read both ways (REF minus REF, and the sides swapped). It runs once because it proves the lab is quiet at
that moment, which does not depend on the workload; one A/A per workload doubled the lab time of a gate arm. A deciding
verdict (median, p95, compose probe, every metric above) of `regressed` in either direction (the build reads worse than
itself, so the lab is broken), digests that differ, or a failing per-arm phase-sum check refuses the invocation: no
workload gets an A/B round, `A/A failed` is printed under the A/A's workload with the reasons, and the exit code is 4
(it comes before 1 and 3). Else every workload gets its A/B, and the results file records the A/A once (`aa`, with the
workload it ran on). An `inconclusive` verdict does not refuse: with about 13 deciding
metrics read two ways at n around 100, a tail metric is nearly always inconclusive against itself, so it prints a line
(`A/A (typing): p95 inconclusive (forward)`) and the A/B goes on; the A/B's own verdicts, budgets and exit codes are unchanged.
A probe that counts a phase twice shows up here, as a refused run, instead of as a verdict about the change. An A/A that
is not judged (a loaded calibration, an error, a workload without per-command samples) proves nothing about the lab and
refuses the invocation like a failed one: `A/A failed: the A/A was not-judged (loaded calibration)`, exit 4. Every
calibration (of an A/A or an A/B) is taken once both sessions are quiet: the wait lets a stream left running by the
last run end first, so a session's own background work does not mark it loaded. The A/A costs one workload's lab time
per invocation.

The results file carries `run_rounds` for every workload: per round and arm, the input p95, p99 and max and the counts of
stalls of 16 and of 100 ms or more, so a tail in the pooled samples can be traced to the rounds that carry it. The
`lsp-typing` digest hashes each server's first 100 messages of the session (not of the round, the flood goes on across
rounds); the `quick-open-large` digest names files by their path under the repository, not under the session's temporary
directory.

**The calibration rows** (report-only, never failing; printed as `report cal-ROW WORKLOAD: KEY value, …` by plain
`--perf`; a key the Nidhogg build does not report prints `n/a (Task 55/57)`): `cal-costs` (`:costs` and `:decisions`
against `(nidhogg-workers--policy)` for `ts-open`, `ts-typing`, `ts-paste` and `image-open`), `cal-pressure` (`:pressure`:
starts per second, mean and max frames, from `ts-typing` and `live-view`) and `cal-pty` (`terminal-output`'s `:ahead`
p50 and max, sampled per command from `nidhogg-workers--test-io-info`). They come from the probe's `:cal` record.

**Machine shape.** `DRGNX_PERF_CPUS=2|4` runs `bin/drgnx test --container` with `--cpuset-cpus` set to one thread of
each of the first 2 or 4 physical cores, read from `lscpu -p=CPU,CORE` (`drgnx-perf-cpuset-args`): `0,1` / `0,1,2,3`
on a machine that numbers its cores first, `0,2` / `0,2,4,6` on one that puts a core's two threads side by side, so
"2 cores" never means one core's two threads. The workers' A/B runs both shapes:

```sh
DRGNX_PERF_CPUS=2 bin/drgnx test --container --perf --ab-env DRGNX_PERF_WORKERS=+SW1+SW2,default
DRGNX_PERF_CPUS=4 bin/drgnx test --container --perf --ab-env DRGNX_PERF_WORKERS=+SW1+SW2,default
```

Tests: `test/unit/perf-workers-test.el`.

### The workers' workloads

Eighteen workloads (`harness/drgnx-perf-workloads.el`, the session side in `test/fixtures/workers/perf-session.el`) measure
what the Nidhogg workers take off the main thread. Each types the same 6 commands into the editor while the work runs; the
first key starts it (from a timer, as it starts for a user), so the keys and the work overlap. Each has `:complete-when`
(`:complete-ms`, polled at idle) and `:digest` (equal on and off), and a budget row `(W PATH LIMIT :report-only STEP)` in
`test/perf/budgets.eld`: the limit is the design's table (V2 §1 or drgnx's existing row), never a first run. A row fails
only after `DRGNX_PERF_LANDED` names its step. Seven of them (`drgnx-perf-run-workers-seeded`: `explorer-git-rows` and the
render offload's Quick Open, agent-line and who-is-here pairs) also have allocation, CPU and rows rows, a first run's numbers x 1.25;
the others are on `drgnx-perf-run-unseeded`.

| Workload | What it does | Budget rows (step) |
|---|---|---|
| `lsp-burst` | three jsonrpc connections to `test/fixtures/lsp-replay.el`, replaying recorded rust-analyzer, clangd and tsserver traffic; each sends completion answers of 0.5, 1 and 3 MB, three rounds. `:lsp :handler_ms :max` is the slowest handler after the server wrote its answer's last byte (the server sends that time next, `LSP_REPLAY_STAMP`); the workload puts no advice on jsonrpc, which would keep Nidhogg's framing off. `:lsp :framed` counts the framed connections. Each request carries the runner's own completion deadline as its jsonrpc timeout (60 s); a request that times out is a handled failure, reported as `:lsp :timeouts` (count) and `:lsp :timeout_ids` (`CONNECTION/ID`), never a silent hang | input p95 16, no 16 ms stall, `:lsp :handler_ms :max` 50 (ot4; the A/B judges it too) |
| `lsp-typing` | the same servers flood 300 recorded diagnostics and progress messages a second (`:lsp :framed` as above) | input p95 16, max 50 (ot4) |
| `ts-open` | 1 and 2 MB files in `c-ts-mode`, `typescript-ts-mode`, `python-ts-mode`, opened one after the other in a second window | `:ts :draw_ms` 16 (first draw), `:ts :colored_ms` 500, no 100 ms stall (ot2) |
| `ts-paste` | `C-y` of 500 KB into a 1 MB C file, then typing (a p95 needs 100 commands over the repeats; every repeat starts from the file on disk) (electric-pair, show-paren, which-function on) | input p95 16, `:complete-ms` 300 (ot2) |
| `ts-typing`, `ts-typing-unclosed` | typing balanced / unclosed code in that file; complete (and the digest read) once every typed character's command has run and the colour has settled: no parse job or deferred region for the buffer, and jit-lock's contextual refontification after the last key done | input p95 16 (ot2) |
| `compile-flood` | `compile` (comint, a pty) of a generated 200k-line log; the digest is the count and md5 of the log lines that arrived, checked against the file | input p95 16, p99 50, max 50 (ot3) |
| `image-open` | a 4K PNG screenshot, then the 20-image Markdown preview through `drgnx-markdown--insert-html`; every repeat clears the image cache first (or only the warm-up decodes), and `:preview_drawn_ms` waits until no decode is pending on Nidhogg's image worker | no 16 ms stall, `:image :screenshot_ms` 16, `:image :preview_drawn_ms` 500 (ot6) |
| `explorer-expand` | the hub up; `big/` of 5,000 files opened on the Explorer's rows path, timed from the fire to its first file's row drawn (the hub lists it). 2026-11-11, pinned, release hub, 3 runs: 4.5, 4.6, 4.3 ms, the rows in the key's own frame | `:expand_ms` 10 (plan sja-complete's gate), no 16 ms stall (ot8; alloc p50 6565–6670 and cpu p90 3.6–3.8 measured, seeded with ot8) |
| `explorer-git-rows` | the hub up (a hub of the workload); the status of a 25k-file repository read by the hub, the letters as its rows. The Lisp twin `explorer-git` went with the Explorer's switch to the hub's rows (plan sja-complete E4); its last numbers: the whole operation (first key to the letters applied) 1549 kB, 47 ms against 1640 kB, 54 ms here (52 rows; the cost is the key and its redisplay), 6574 to 6589 objects a key against 6542 here. On the Explorer's rows path (2026-11-11, pinned, release hub, 3 runs): 6684 objects a key, cpu p90 3.5-3.7, the whole operation 674-737 kB, 51-64 ms | input p95 16, no 16 ms stall, `:alloc :p50` 8357, `:cpu_ms :p90` 4.7, `:rows` 1, `:complete-kb` 922, `:complete-cpu_ms` 80 (the rows path's numbers x 1.25; ot5, report-only) |
| `explorer-first-open` | a git tree the size and shape of the audit's (10,979 files: 40 Lisp files with their `.elc` at the root, 60 folders of 180 files: a root of 140 entries, inside the 150 the hub's rows hold), the Explorer on it (the hub's rows); each of the 40 files opened as a click on its row does (`drgnx-explorer-preview`) and redisplayed, collections taken out | `:first_ms` 150, `:later_ms` 40: not yet measured on the audit-sized tree (the bars are a guess, to be set from the first full-set run). In a 40-file tree the first open took 25-99 ms and later ones 19-23 ms (2026-11-17); the audit's 602 ms first click (E4) was not reproduced there. A trace of the first open (hook functions timed) put 31 ms of 60 in the line numbers' first use, 5 in vc-refresh-state and 3 in the language-pack hint |
| `quick-open-large` | `project-files` of a 200,000-file git repository (Quick Open's listing) | `:complete-ms` 100, no 16 ms stall (ot5) |
| `explorer-watch` | the hub up, the Explorer on a folder of 20 files on its rows path; after the first key 50 files are made in it (the last iteration's 50 removed first). Its check fails with a Lisp `file-notify` watch in place or off the rows path (plan sja-complete E1: the hub watches the listed folders) | `:settle_ms` 300 ms (from the last write to all 50 rows in the Explorer); allocation, CPU and rows report-only like the other workers rows. First runs (2026-11-10, release hub, pinned, two runs): settle 52.2 and 51.4 ms; input p90 3.3 ms, max 9.9; 6671 objects a key (p50), cpu p90 3.3 ms |
| `quick-open-typing` | Quick Open (its key, C-p, queued as the user's command) in the 200,000-file repository, then `d012/f001.txt` typed a key at a time and `C-g`; the hub's ranked rows (the session starts a hub). Done once every key reached the minibuffer on the hub's rows and the first list came before the first key. The query has no space: a plain `completing-read` takes SPC as `minibuffer-complete-word`. The paired old-path row (`quick-open-typing-old`, alloc p50 8003808) is retired | `:alloc :p50` 4905, `:cpu_ms :p90` 1.4, `:rows` 0 (ot5; measured x 1.25) |
| `agents-line-motion` | 20 `<down>` in a large Lisp file while three agents' frames arrive, one per command; the editor line's name from the outline. The paired old-path row (`agents-line-motion-old`, alloc p50 7298) is retired | `:alloc :p50` 6869, `:cpu_ms :p90` 4.5, `:rows` 0 (ot5; measured x 1.25) |
| `presence-burst` | who is here with 30 agents over 90 files (six folders), then 20 `<down>`, each followed by one agent's move to another file: the hub's `agents-here` model diff (an agent node and a file node) and the rows patch naming it, read node by node. No hub: the model and the patches are the hub's shape, the model strings made before the run. The paired old-path row (`presence-burst-old`, alloc p50 201040) is retired | `:alloc :p50` 16084, `:cpu_ms :p90` 1.4, `:rows` 0 (ot5). Measured 2026-11-08, pinned: alloc p50 11832, cpu p90 1.31 |
| `autosave-typing` | a 50 MB buffer, the keyboard loop's auto-save at the first key (`nidhogg-workers--test-keyboard-auto-save`, `read_char`'s call: a `do-auto-save` from Lisp never leaves the main thread); the digest is the auto-save file's md5; each repeat kills the buffer the one before made (they once stayed, 100 MB that the `memory` row read) | input max 50, `:complete-ms` 1000 (ot8) |

`terminal-output` and `live-view` keep their rows. Their output depends on the clock (a paced stream, an
endless `seq` loop), so a digest that is equal on and off needs a fixed-length run; that is DEFERRED, not done here.

**Fixtures.** Generators, not big files: `test/fixtures/workers/generators.el` writes the sources (1 and 2 MB per language),
the compile log, the 5,000-file folder and the 25k- and 200k-file repositories when a workload sets up. The pictures are
`make-images.sh`'s output (ImageMagick; `screenshot-4k.png`, `images/`, `preview-20.md`). The language-server traffic is
recorded once from the real servers by `capture-lsp.sh` (run it in the container: `.claude/tmp/ctr.sh --image
localhost/drgnx-dev:f45 --memory 6g -- bash test/fixtures/workers/capture-lsp.sh`): a server the image lacks (clangd,
rust-analyzer, Node and typescript-language-server) is installed for that run only; the corpora are
`corpus-NAME.eld.gz` and `manifest.eld` gives the message count and byte total a replay must reproduce (a test checks it).
`lsp-replay.el` serves a corpus (`LSP_REPLAY_CORPUS`), with `LSP_REPLAY_COMPLETION_SIZES`, `LSP_REPLAY_FLOOD` and
`LSP_REPLAY_STAMP` (a `$/replaySent` notification with each answer's id and write time after the answer).

**A report-only run** (the baseline; a Nidhogg with workers, under the lease, no A/B):

```sh
DRGNX_PERF_WATCHDOG=on DRGNX_PERF_WORKLOADS="lsp-burst lsp-typing ts-open ts-paste ts-typing ts-typing-unclosed compile-flood image-open explorer-expand explorer-git-rows quick-open-large quick-open-typing agents-line-motion autosave-typing" \
  .claude/tmp/perf-exclusive.sh bin/drgnx test --container --perf
```

### The Work space's workloads

`harness/drgnx-perf-work.el` (the session side: `test/fixtures/work-space-thirty-fixture.el`). Every workload but
`work-trail` runs against **30 mock agents streaming in a real hub**: `test/fixtures/work-space/thirty.json`
(`vegvisir`'s fixture too) built into three git repositories (`org`, `drgnx`, `nidhogg`) and a worktree per agent
under a temp directory. Each agent is a `ratatoskr-mock acp` of its own profile whose one turn edits the files the
description names (120 in all), reads one, records a decision where the description has a conclusion, starts a
subagent where it has a parent, then makes a chunk, a read step and a second of quiet for fifteen minutes. Each
gets the text of its ask. `$DRGNX_RATATOSKR_BIN` is needed as for the agent workloads. **Setup, `:each` and `:check`
call the fixture's premise**, which signals when fewer than 30 sessions are busy, when the map holds fewer than 30
agents, or when the map is not shown (hidden) to the hub and on screen as the workload says: a workload that did not
get its situation fails instead of measuring something else. Mock agents only; nothing reaches a subscription.

| Workload | What it does | Measured (budget row) |
|---|---|---|
| work-nav | 300 map keys (Tab, right, left, down and up, 60 each) with an agent selected, the 30 agents streaming: the absolute key budget the GUI tier's `drgnx-work-gui/keys-stay-fast-during-a-leg` leaves to the pinned island | `:input :p95` 16 ms; `:stalls` 0 (`:frame_kb`, the client's frame, went with it in render offload Task 34); report-only until the render offload's combined pass: `:alloc :p50` 1119 objects per key (a tenth of 2026-11-07's 11191), `:cpu_ms :p90` 11.31 and `:rows` 0 as measured then. On the hub's rows (Sjá's keys; 2026-11-12, pinned: input p95 4.4 ms, alloc p50 4764–6081, cpu p90 3.1–3.9 ms). Where a key's objects went then (counters around the functions): the key itself (`drgnx-work-map--nav`, the class step's overlays) about 450–650; the redisplay after it about 3500–4000, of which the display engine's relayout of the map's window about 2600–3500 (any change in it, a text property on one span included; a plain buffer's 49: the rows' image displays about 1300–2000 conses, their faces about 1200 vector cells) and the status bar's mode line, redrawn as point moves, about 800. Both wastes are gone: Nidhogg's image cache hashes a spec in place (no filtered copy per image per redisplay) and the status bar asks for no redraw on a move its bar does not show (`drgnx-statusbar--post-command`). After (2026-11-12, pinned, a Nidhogg with the hash): alloc p50 3858, input p95 4.4 ms, cpu p90 3.45 ms; a key's redisplay is now about 300 conses and 1660 vector cells (the faces: a copy of the map's text without faces relays out for 49 objects), its post-command hooks about 50. The faces' cells were font spec copies: each merge of a face with a float :height, a family or a weight of its own (and, with `default` remapped, every face lookup) copied the spec it cleared. Nidhogg keeps those copies (`font_clear_prop`'s cache, checked before reuse); with it (2026-11-12, pinned): alloc p50 672 (p90 2582: the keys that scroll or relayout more), input p95 3.6 ms, cpu p90 2.99 ms, 0 stalls. Split per key then: the command and its hooks about 630, its redisplay p50 44 (mean 420) |
| work-relayout | 320 layout commands (`f`, `o`, `1` to `6`, 40 times) on the hub's rows: a layout is the first row patch applied while its `work/map/set` waits for the answer (the hub sends the rows first, on the same connection), drawn when the view has nothing pending; an answer with no patch before it changed no row and counts as lost, and no command waits for it. Each command first waits up to a second for the layout before it to be drawn; the lab's p95 needs 100 samples | `:relayout :p95` 50 ms, from the command to its layout drawn; `:stalls` 0; report-only until the combined pass: `:alloc :p50` 12842 (a tenth of 2026-11-07's 128420), `:cpu_ms :p90` 59.16 and `:rows` 0 as measured then. 2026-11-12, pinned: the layout waited for the view's 0.1 s throttle (live patches keep the map drawing) and the next command's wait drew it, so p95 228.9 ms and alloc p50 32563; with the answer hurrying the draw (`drgnx-work-map--answered`), p95 22.5 ms, alloc p50 4206, cpu p90 2.2 ms. A layout that moves is drawn by the motion (`drgnx-view-draw-now`, not the view's timer): the lab sees both draws; seeing only the timer's, it read the next live draw as the layout's (p95 87–96 ms) |
| work-list-nav | the work-nav keys (300: Tab, right, left, down and up, 60 each) with the map as a List (the 30 agents streaming; the List's rows are the kit's pieces, a task's agent mark, chips and state word at a stop) | `:input :p95` 8 ms; `:stalls` 0 |
| work-list-filter | 360 presses of `.` (Active, Completed, All) on the map as a List, each answer's rows drawn as in work-relayout; the lab's p95 needs 100 samples | `:relayout :p95` 50 ms, from the key to the rows drawn; `:stalls` 0 |
| work-live | 30 s with the map shown and the agents streaming, on the hub's rows (checked: the map got at least 30 updates: the newest version the hub sent it, its patches' or, where Sjá holds its rows, its model's, whichever is newer, as the rows' version moves only when a card's text changes; the paired row `work-live-old`, the map's Lisp frames, went with that path in render offload Task 34) | `:draw_ms_s` 40 (the view's `:draw-ms` per second); `:slice_ms :max` 4 (each draw of the map's view); `:stalls` 0; not judged: `:class_ms` (each class step's wall ms, `drgnx-view-nav-class-step`) and `:class_ms_total` (2026-11-11, pinned, release hub, 3 runs: 242–271 steps, total 7.2–8.0 ms with the walk of every node drawn, 2.9–4.3 ms with the row → ids index; p95 0.04 → 0.02 ms); report-only until the combined pass: `:draw_kb :p50` 40 (the Lisp frames drew 831 kB). Run on a Nidhogg with Sjá: the workload fails when the map is not on the hub's rows. First run (2026-11-08, pinned, the line's GUI image): rows 38.9 kB p50, 1.26 draw ms/s, slices ≤ 0.43 ms; old 814.2 kB, 13.86 ms/s, ≤ 3.77 ms |
| work-typing-shown, work-typing-hidden | the typing workload's six strings with the map shown in the editor's other window, and with it open but shown nowhere (the hub told: no deltas) | `:input :p95` 16 ms each, `:stalls` 0; the rule between them (shown at most 1 ms over hidden) is `drgnx-perf-run--relative-fails`, judged when both are in the run |
| view-patch | no hub: a hub-fed view (`drgnx-view-patch-attach`) holding 30 agents' cards (150 rows, a run of faces, an item id, two stops and an image each), then 100 patches, each replacing one row of every agent (30 rows), parsed from JSON, applied and drawn | report-only until the render offload's combined pass: `:alloc` (objects for the parse, the apply and the draw), `:draw_kb` (kB the draw made), `:slices`, `:rows`. First smoke run (2026-11-07, GUI container): alloc p50 6052 objects, draw 6.7 kB |
| work-nav-rows | no hub: a map-shaped hub-fed view (30 agents, each with an ask above and a file below: 90 rows, each holding its node's span) and its model in Sjá, agent 00 selected; then 100 keys held with no time between them (right and left, the team walk, up and down) through `drgnx-view-nav`; then Sjá's apply of a 30-agent reset on a fresh view (20 times) and of a one-node field patch (40 times). Needs a Nidhogg with Sjá | report-only until the combined pass: `:alloc` (objects per key), `:classed` (overlays the class step made and deleted per key), `:hub_calls` (after the selection settled: the one trailing notice), `:reset_us` and `:field_us` (the design's targets: a reset ≤ 2 ms, a field patch ≤ 100 µs). First run (2026-11-07, GUI container): alloc p50 688 objects per key, 12 overlays per key, 1 hub call, a reset p50 271 µs, a field patch p50 3 µs |
| work-trail | a mock session whose one turn took 10,000 read steps (checked: its newest step is 10,000 or more); the trail opened on the hub's rows until its first rows are drawn (errors when it is not on them) | `:draw_ms` 100; `:rows` reported. A new step is the hub's patch, as view-patch and work-live measure it: the Lisp append and its row `:append_ms` went with render offload Task 34 |
| schedule-open, activity-open | the 30-agent workspace in a real hub (the map on the hub's rows); the Timeline opened in that form until its first rows are drawn (errors when it is not on the hub's rows) | `:first_rows` 100; `:rows` reported |
| schedule-zoom | the Schedule, zoomed 110 times (week, day, alternately); each zoom timed from the key to the rows of the new window drawn | `:relayout :p95` 50 |
| activity-step | the Activity of the 30 streaming agents until 100 of its draws are seen (90 s at most) | `:patch :p95` 4 |
| activity-typing | 100 keys typed in a buffer while the Activity is shown | `:delta` 1: the Timeline's own hub calls (`work/trail/*`, `work/schedule/*`) in them |
| now-line | the following Schedule for 5 s with the 30 agents streaming | `:rows_per_5s` 1: the row patches it takes |
| trail-long | a hub whose store (the session's data folder, which the hub shares) holds a seeded 2,000-step session; its trail on the rows path, the model's `steps` the last 500; from the newest step, `up` until the first: a key that stops at the window's edge asks `view/window` and runs again in the next window. Errors when the first step is not reached or Sjá held more than 500 steps. Needs a Nidhogg whose Sjá answers `more` from `follow` and reads `window` | plan sja-complete W1: `:key_ms` p95 ≤ 16, `:page_ms` p95 ≤ 50 (the key past the window lands within one `view/window` round trip), `:list_max` ≤ 500; `:line_ms` (from the key to the model line's arrival) and `:handled_ms` (the model line's handler) not judged. A page ends when the waiting key has run (`drgnx-perf--wait`, below the table). 2026-11-10, pinned, release hub: key p95 0.05 ms, page p50 18.4 ms (max 19.0), line 17.7 ms |
| work-board | no hub: the Board of 200 cards in 6 columns (each a plan task with 0 to 5 of 5 steps done) on the hub's rows path, its model in Sjá and its rows (titles, states and progress bars) shaped like `work::trail::board`'s, as the hub sends them at 1200 px; from the first card, 40 moves (down, down, right, left, down, 8 times). Errors when the Board is not on the rows path or the keys moved nothing. Needs a Nidhogg with Sjá | plan sja-complete B1: `:input :p95` 16 ms; `:alloc :p50` 4750 objects a key, its old path's (work-board-old, alloc p50 4750-4752 and input p90 7.7-8.1 ms, measured before that path went in B2); `:cpu_ms :p90` 14.4; `:rows` 0. 2026-11-10, pinned, two runs each: before the bar alloc 1932-1944, input p90 7.0-11.5 ms; after 1942-1944, p90 8.7-10.1 |
| density-2gb | a 2 GiB generated log (a 4 MiB block 512 times) open as a large file, its minimap the density strip: the hub's scan pushed to Sjá in parts (`view/minimap/density.rs`), each part timed by an advice on `drgnx-hub--model-pushed` | `:first_ms` 250 (the first part: the scan sends it while the next block, as slow as the slowest so far, would still end before 250 ms); `:part_ms :max` 1 (the editor's thread per part). `:parts`, `:buckets` (1024) and `:whole_s` are reported. The hub's own 200 MB row is `density_200mb_log` (`#[ignore = "perf lane"]`, release, with the perf lane's Rust tests): the buckets tile the file, the counts equal `grep -c`, a cancel at the third block stops it |
| search-window | the Search view on the hub's rows path over 300 files of 100 needles (30,000 matches, 30,300 entries: `order` a window of 20,000); the rows grown to the window's end 300 at a time (as scrolling grows them; an `upto` more than 400 rows on sends a block after a gap row, and before S1 one far `upto` sent ~20,000 rows in one patch, over the hub's 16 MiB per client); 12 rounds, each from the first window and the match 50 entries before its end, Next Match until the selection pages into the next window (at most 200 keys): 12 page samples a run (with 12, p95 is the max). Errors when a key goes back (a wrap at the window's edge), a round pages no window, or Sjá held more than 20,000 | the same rows as trail-long (`:list_max` ≤ 20,000); `:from` and `:to` the entries it went between; `:line_ms` (the hub's part) and `:handled_ms` (the model line's handler) not judged; pages timed as in trail-long. `:page_each`, `:line_each` and `:gc_each` (collections and their ms during each page) list the samples in order. The 50 ms bar is judged on `:page_nogc_ms`, the pages no collection landed in; `:gc_pages` counts the others, which stay in `:page_ms` (the workload never idles: a held key does not either, so the hitch is real; SJA-PAGE-GC-1). After S1 (2026-11-10, pinned, release hub, 3 runs of 12 pages), with a move that does not look at the entries both windows hold: page p50 33.6–34.5 ms (line ~17, handled ~17; was p50 44–46, line ~27.5), p90 37–38; the one slow page a run (108–117 ms) is a full collection of the editor's heap (77 ms) that lands in it, as `:gc_each` shows (the pages without one: max 42.5). What a page conses sets how often that collection comes: `:page_kb` and `:key_kb` (kB a page and a key between pages, from `memory-use-counts`), `:page_counts` (the page's object counts, medians), `:key_gcs`, and the framed batches' bytes per page, `:page_wire_model_kb` (model lines that came to Lisp as strings), `:page_wire_other_kb` and `:page_model_lines` (each model line's bytes, `sja` for one the reader pushed to Sjá itself). 2026-11-11, pinned, release hub, 3 runs each: the line as a Lisp string, page p50 36.5–37.2 ms (max 118–121), 1 page in 12 with a collection, page_kb 1540; pushed to Sjá by the reader, p50 35.3–37.2 (max 42–52), none, 366; and the match nodes' paths cut too, p50 24.3–25.4 (max 28–30), none, 224.5 (search-retype's collections 25 → 6, replace-typing-rows `:complete-kb` 7080 → 1950). Before: key p95 8.9 ms, page 42.8 ms (line 27.8, handled 14.4), after the window moves by a step (2,000) as the move alone, its list as splices that name `from`; before, page 160 ms (the whole doc rebuilt and diffed, the window moved by half, the list whole) |
| search-context | the Search view over 100 Rust files of 10 functions, each 10 lines calling `needle` (10k matches, 1,000 context label rows); after one search with labels and one without, 10 of each, alternating (`drgnx-search-context` let-bound for the search). Errors when a search draws no rows or does not list 10,000 matches in 60 s | `:first_ratio` ≤ 1.10 and `:done_ratio` ≤ 1.15: the p50s with labels over those without, of `:on_first_ms` / `:off_first_ms` (from the search's start to its first rows drawn) and `:on_done_ms` / `:off_done_ms` (to the later of those rows and the search's end); report-only otherwise |
| search-pattern | the Search view with `{}` on (Rust) over 1,000 Rust files of 10 functions of 10 lines; their lines call `other(2, x)` except, in every tenth file, each function's first line, which calls `needle(1, x)` (1,000 matches in 100 files); 100 searches of `needle($A, $B)` (the pattern's name narrows the files to 100) and 5 of `$F(1, x)` (no name: every file parsed), after one of each. Errors when a search draws no rows or does not list 1,000 matches in 60 s | `:first_ms` p95 ≤ 300 (start to the first rows drawn) and `:done_ms` p95 ≤ 2000 (to the later of those and the search's end); `:meta_first_ms` / `:meta_done_ms` reported |
| search-lists | the empty Search view (Find empty) with 100 saved searches (10 pinned, with their live counts) and 50 recent ones, as the hub gives them; its lists drawn 100 times after one to warm up (`drgnx-replace--lists-draw`) | `:draw_ms :p95` 5 ms (spec §8) |
| search-scopes | the Search view on a repository of 5,000 files in 50 folders: a branch `work` off `main` that changed 50, 50 more staged, 50 more changed in the tree; a search of nothing in Changed, Staged and Branch (against `main`), one to warm up and 20 of each. Errors when a search does not end in 30 s | reported, never failed (git's and the disk's time): `:changed_ms`, `:staged_ms`, `:branch_ms` from a search's start to its end (the scope's list, then rg over its files: an upper bound of the list; spec §8: Changed 60, Staged 40, Branch 120 ms p95) and each scope's `_files` |
| search-regroup | the Search view listing 10k matches of `needle` on the hub's rows path, grouped by Files: 100 Rust files in 10 folders (`dNN/mod/`, a chain the Folders tree joins), each 10 functions of 10 lines that call it (so Folders and Symbols change the model and the rows); then 120 regroups by key (`M-g`: Folders, Symbols, Files in turn), each followed 50 ms later by `<down>` and 0.6 s of no input. A regroup sends the first 2,000 entries of the model with the first window's rows; once they are drawn the view asks for the whole window (`view/window`), which drains after them. Errors when a regroup draws nothing or never drains the whole window | `:first_ms :p95` 50 ms (spec §8: from `M-g` to its first window drawn), and the same per grouping, `:tree_ms`, `:symbol_ms`, `:file_ms`. Reported: `:follow_ms` (the whole window's drain, after the first window), `:settle_ms` (from `M-g` to that drain's end), `:key_wait_ms` (for `<down>`: how long after the drain's start it ran, when it came while the drain held the editor; 0 otherwise) and `:key_in_follow` (how many did), with the harness's `:input` and `:present` for both keys. First runs (2026-11-12, release hub, pinned, 2 runs of 120): first window p95 48.3 / 42.2 ms (p50 ~37.5; Folders ~32, Symbols ~38, Files ~39), the follow-up drain p95 8.6 ms (max 17.4), settle p95 ~145 ms (the hub's answer and the model's throttle), `<down>` in a drain once in 240 (13.6 ms), `:input` p95 21 ms. Before the first window (the whole 20,000-entry window re-parented at once): p50 75, p95 85 ms |
| search-sheet | the Search view listing 10k matches of `needle` in 500 Rust files (20 lines each) on the hub's rows path, the replacement `pin`; Replace All 20 times after one, each sheet cancelled. Errors when no sheet shows, its hunk never comes or it lists other than 500 files | `:show_ms :p95` 300 ms (spec §8: from the command to the sheet shown, the edit set asked, answered and drawn). Reported: `:hunk_ms` (to the selected file's hunk in the sheet). The edit set alone is the hub's row `perf/search-write` (`search-edit-set-10k`). First run (2026-11-12, release hub, pinned, 100 sheets): show p95 214.7 ms (p50 175), hunk p95 365 ms (the sheet drawn again with it). Before the sheet measured its edge once per draw (each of its 500 rows measured every file's head and tail) it never showed within 10 minutes |
| search-apply-open | the Search view listing 200 matches in 50 Rust files (4 lines each), every file open in a buffer; Replace All without the sheet (`C-u`), `needle` to `pin` and back, 20 times after one. Errors when the write never ends, other than 50 buffers take it, or a buffer is left unsaved or holding the old text | `:lisp_ms :p95` 100 ms (spec §8: the Lisp writing the hub's edits into the 50 buffers, one undo group each, saved). Reported: `:done_ms` (from the command to the write's end, `search-change`). The closed files' write is the hub's row `perf/search-write` (`search-apply-500-closed`). First run (2026-11-12, release hub, pinned, 100 writes): Lisp p95 16.0 ms (p50 15.4), the write's end p95 28.3 ms |
| search-edit | the Search view listing 5,000 matches in 300 Rust files (17 lines in 200, 16 in 100); Edit Results opened 20 times after one; then the first 5 lines of each of the first 100 files changed (`needle` to `pin` and back) and saved, 20 times after one. Errors when the buffer holds other than 5,000 lines or a save says other than "Saved 500 lines in 100 files" | `:open_ms :p95` 400 ms (spec §8: from the command to the buffer made and shown), `:save_ms :p95` 600 ms (from the save to "Saved"). First run (2026-11-12, release hub, pinned, 100 of each): open p95 209.7 ms (p50 152), save p95 71.8 ms (p50 68). Before the buffer's text went in at once with the lines' markers made after it (a marker per line end made as it went, each moved by every insertion after it, and a reopened buffer kept the old ones), open p50 2.2 s, p95 5.3 s |
| search-retype | the Search view listing the 10k matches of `needle` (100 files) on the hub's rows path, point at the end of its query; then 25 times `DEL`, `DEL`, `l`, `e` (`needl`, `need`, `needl`, `needle`: 100 keys, each a search of 10k matches), 0.6 s of no input after each key (the typing pause, `drgnx-replace-delay` 0.25 s, runs out; the next key can land while the rows stream) and 1.5 s after every fourth (the harness's `(:pause SECS)` action). Errors when a key's search drew no rows before the next key, or the last search did not end | `:input :p95` 16 ms, `:input :max` 50 ms; `:search_first_ms :p95` 50 ms; `:settle_ms :p95` 450 ms; allocation, CPU and rows are unseeded until its first runs on the desktop island. Reported: `:first_ms` (from the key to the first rows of its search drawn, the typing pause included: the hub's reset of the rows, then the first patch drawn, `drgnx-view-patch-patched-functions`), `:settle_ms` (to the later of those rows and the search's end with all 10k matches), `:search_first_ms` (from the search's start to its first rows), `:keys`, `:settled`. First run (2026-11-10, release hub, pinned, one run): input p95 1.7 ms, max 1.9; first rows p50 365 ms (search start to first rows 115); settle p50 365, max 386; 25 collections (26 ms each) over the 100 keys. Once a quiet view's first draw waited one frame, not the whole throttle (two runs, same day): search start to first rows p50 31-33, p95 33-35 ms; first rows
| search-modes | the Search view's Symbol and Meaning modes over a hub index of 50,000 chunks: 25,000 synthetic Rust files of 10 functions each (Hrafn's timing rows' shape, each function calling 4 others drawn Zipf-like; a fixed seed), a git project indexed by tier 1 (the session has no model: Meaning's hits are keyword and symbol ones, as `search/query`'s). 100 Symbol searches of the names Hrafn's usages row asks (`fn_name((r * r * 31) % 200, r % 10)`, the names its 50 ms `search/usages` budget is set on), each also timed as a `search/usages` call, in its answer's callback and through `drgnx-hub-call-sync` as a command waits for it; 20 of `parse_request_0_0`, the most called function (tens of thousands of uses); then 100 Meaning searches of 6 questions in turn, each paired with a `search/query` of the same question (`k` 100, code; which goes first alternates), after one of each. Each search is followed by 200 ms for the view's last draws. Errors when the index holds fewer than 50,000 chunks after 15 min, or a search draws no rows in 60 s | `:symbol_first_ms` p95 ≤ 50 (start to the first rows drawn) and `:meaning_over_ms` p95 ≤ 20 (a Meaning search's first rows less its pair's `search/query`); reported: `:symbol_patch_ms` and `:meaning_patch_ms` (start to the hub's first rows patch), `:usages_ms`, `:usages_sync_ms`, `:query_ms`, `:meaning_first_ms`, `:symbol_hot_first_ms`. Runs (2026-11-12, release hub, pinned, three each): before Symbol's and Meaning's reset went with their first rows, Symbol's first rows p50 118 ms, p95 125 (the reset drawn alone, the rows then waiting out `drgnx-view-delay`); after, p50 26 ms, p95 32-43 (the hub's patch at 9 ms). Meaning's over p50 19-20 ms, p95 21-74: its patch comes with `search/query`'s answer, the rest is the view's first-draw wait (`drgnx-view-first-delay`, 16 ms) and the draw. Holding the whole first window put Symbol's first rows at p50 55-70 ms; since the run's first file goes with its reset and the editor sets `drgnx-view-patch-hurry` for these runs (hub.md, Symbol and Meaning), three runs (2026-11-13, release hub, pinned): Symbol's first rows p50 9.1-9.7 ms, p95 12.5-12.8 (the patch p95 12.8-15.5); usages p95 7.7-8.2, through `drgnx-hub-call-sync` 8.9-10.4 (a sync call returns once its answer is read); Meaning's over p95 3.5-12.2. A run on a hub without the stall watchdog had one run in three with a tail (Symbol p95 42-68, max 150-157 ms); none in the three on the watchdog's hub at a 30 ms threshold, whose only reports were one stall of 123-136 ms a run in no named task |
from the key p50 281-283; settle p50 332-351, p95 337-356 (the budgets: 50, and 356 x 1.25). The hub-path pair of `replace-retype`, which went with the Search view's old path (plan sja-complete S2) |

The Search view's git scopes (Changed, Staged, Branch) list their files on the search's thread; their budgets (spec §8:
Changed 60 ms, Staged 40 ms, Branch 120 ms at the 95th percentile, a checkout of 5,000 files with 50 changes each) are
git's and the disk's time, so they are reported, never failed: the workload `search-scopes` measures them through a
release hub, and the hub's ignored test
`git_scope_lists_at_a_checkouts_size` (`view/search/tests.rs`) builds that repository and prints each scope's p50 and
p95; run it optimized, alone on the perf island:
`cargo test --release -p ratatoskr --lib -- git_scope_lists_at_a_checkouts_size --ignored --nocapture`.

A workload's wait (`drgnx-perf--wait`) returns when its condition first held, not when its poll saw it: the condition
is also tried after each hub batch and each timer. The poll (50 ms) can see a change up to 50 ms late: a timer it runs
does not end it, nor a batch another wait inside it took. Spans timed at the wait's return held that (trail-long's
first run read 50.2 ms for an 18 ms page). From 2026-11-10 they end at the change: trail-long's and search-window's
`:page_ms` and terminal-output-10mb's and -100mb's `:wall_ms`; the other waits are setup.

A hub-fed view's rows are drawn by Lisp's inserter (the buffer's `drgnx-view`) or held and drawn by Sjá (no
`drgnx-view`; the Explorer, Search, the Work views, Extensions, Run and Debug, Buffers, the terminal). Workloads read
either through `harness/drgnx-perf.el`: `drgnx-perf-view-rows` (the rows held), `drgnx-perf-view-pending-p` (the
inserter's marks, or Sjá's draw timer armed) and `drgnx-perf-advise-draws` (a timing advice on both draw functions,
`drgnx-perf-view-draws`); `drgnx-perf-patch-functions` (after `drgnx-perf-watch-patches`) hears each row patch a view
takes, `reset` or `rows` when Lisp parsed it, `sja` when the reader pushed it to Sjá, which does not say whether it was
a reset: the search workloads take a search's first patch as its reset either way. On Sjá, work-live's `:draw_ms_s` is the sum of its timed draws and its `:long` entries have
no TOUCHED or ROWS (nil).

Beside the budget rows the workloads report where their time goes (results JSON, not judged): work-relayout's
`:to_frame` (command to the frame's arrival), work-live's `:long` (each draw over 4 ms as `(MS TOUCHED ROWS GC-MS)`),
work-trail's `:settled_s` (seconds from the turn to its 10,000 steps readable) and, when the hub never holds them, a
trace of the newest step with the hub's and the session's CPU seconds in the premise's error. work-trail's wait for
its draw ends by throwing out of one bounded `accept-process-output` when the view's draw ends: no timer wakes it.
The relayout's wait for a draw is the same: a hook after each draw, no 1 ms timer; work-live waits its 30 s in one wait
that wakes only for process output.

The timing rows belong on the desktop's perf island (`perf-exclusive.sh` outermost; the relative rules need the shown
and hidden workloads in one run). Allocation, CPU and rows are not budgeted yet (`drgnx-perf-run-unseeded`). The Rust
rows (`vegvisir`'s layout and core step, the shell parse, the trace rows) are their crates' tests.

## Slow frames in another configuration

Start with Show Freezes (the watchdog's report) and the stalls probe above. A new frame under drgnx takes ~66 ms (in a session) and ~190 ms from a daemon (`emacsclient -c`). The 2.1 s
frames seen with an earlier reference configuration do not reproduce in an isolated session ([scenarios.md](scenarios.md)):
they depend on live state — restored workspace layouts, many buffers, language servers. To see what a slow frame
spends in your own daemon — this changes it while it runs (advice and wrapped hook entries, undone at the end:
only what the audit added is taken out), so do it only when you choose to:

```sh
emacsclient -s SERVER -e '(progn (load "<checkout>/harness/drgnx-perf.el") (drgnx-perf-audit-begin) (profiler-start (quote cpu)) t)'
emacsclient -s SERVER -c          # open the slow frame, then close it
emacsclient -s SERVER -e '(progn (profiler-stop) (format "%S" (seq-take (drgnx-perf-audit-end) 15)))'
```

The audit lists the hook functions that ran while the frame opened (`after-make-frame-functions`,
`server-after-make-frame-hook`, window hooks …), costliest first.

## Profiling a workload

When a number moves and reading the code does not say why, profile the workload: with `DRGNX_PERF_PROFILE=1`, each
workload's measure runs under Emacs's CPU and memory profilers (`drgnx-perf-profiled`), and its report goes next to
the results file as `RESULTS-WORKLOAD.profile.txt` (in the temp directory without `DRGNX_PERF_RESULTS`):

```sh
DRGNX_PERF_PROFILE=1 DRGNX_PERF_RESULTS=out/run.eld DRGNX_PERF_WORKLOADS=panel-replay bin/drgnx test --container --perf
```

Per profile, memory (bytes sampled) then CPU (1 ms samples), the report has the call paths, callers above callees,
and the functions sampled most with up to three of their callers; a path under 1% of its profile's samples is left
out. A workload without typed input profiles its measure; one with typed input (typing, the terminal and panel
floods, Replace) profiles from before its first key to the end of its completion wait, the measure not wrapped again.
The setup is never profiled. The report is the last of the repeats, and is written when the measure fails too. The profilers cost time, so a profiled run's numbers are not judged against
the budgets: read the report, then run the workload again without it.

A `frame-parameter` in a report's most-sampled functions is a parameter Emacs does not answer itself: for anything
but a few (`name`, the scroll bars, the colours, `display-type`, `background-mode`) it copies the frame's whole
parameter list (about 1.4 kB on a graphical frame) to read one value. Keep such a value where reading it conses
nothing (the UI scale is a frame-weak table, `drgnx-pixels-set-ui-scale`), or check something cheaper first (the
save before a client closes looks at its frames only when the client made one), and hold the path to a cons check
like `drgnx-pixels/the-scale-conses-nothing`.

## Tests

`test/unit/perf-modal-test.el` (the evil workloads, their budget rows, the 1 ms rule, `DRGNX_PERF_WORKLOADS`), `test/unit/perf-test.el` (statistics, the probes, the audit — including that it never stops a function from removing
itself — budgets, history), `test/unit/core-gc-test.el`, `test/unit/gc-census-test.el` (the census); the workloads run
with `drgnx test --perf`.

### typing-with-index: provisional budget

Budget p95 22 ms, max 50 ms, **provisional**. The ruled target is `typing`'s 16 ms. The 22 is the worst of 3 runs, rounded up
(p95 12.2, 17.2, 21.1 ms; max 19.4, 24.0, 25.2 ms), taken on 2026-10-18 at a load average of 7 to 8, where the p95 rose with
the load. `typing` alone reads 3.5 ms on a quiet machine, so the loaded index is not shown to cost anything yet.
A quiet-machine `bin/drgnx test --perf` run pins the number: set the p95 to 16 if it holds, and drop this note.

The workload's setup starts a hub of its own (`$DRGNX_RATATOSKR_BIN`, a test-hooks build, as the agent workloads do),
makes a git project of the checkout's `core/` and `wb/` in a temporary folder (the container's `/src` is not a git
project) and waits for tier 1. It runs tier 1 only: tier 2 needs an embedder, and the container has no model, so the
real-model variant on the perf island is still to be added.

### Hrafn's rows

The Rust rows are `#[ignore]` tests that print their figures and assert the budget table's constants. They are not in
`budgets.eld`: a row there without a workload in a `--perf` run fails as "not measured". Each runs alone on the
desktop's pinned island (`perf-exclusive.sh` as the outer wrapper, `DRGNX_PERF_CPUS=4`).

| Row | Where | Budget |
|---|---|---|
| tier 1 of a drgnx checkout; one saved file searchable | `ratatoskr/tests/timing.rs` (`tier1_of_a_checkout_and_one_saved_file`) | 60 s; 1 s (the references cost about 12 % of a full tier 1, paired on the island; the row prints the store's growth from them) |
| `search/query` p95, 50,000 and 100,000 synthetic chunks, vectors on | the same file (`query_p95_at_50k_chunks`, `…_100k_…`) | 100 ms; 200 ms |
| the agent tools at 50,000 synthetic chunks with references (each function calls 4 others, drawn Zipf-like): repo map cold (graph built) and warm p95, usages p95, symbols p95, outline p95, graph cache | the same file (`agent_tools_at_50k_chunks`) | 1,000 ms, 150 ms; 50 ms; 20 ms; 10 ms; 64 MB |
| built-in embedding tokens/s (GPU), VRAM at 4,096 tokens | `hrafn-embed/tests/timing.rs` (`bench_tokens_per_s`) | 20,000; 800 MB |
| CPU fallback tokens/s on 4 cores | `bench_cpu` | 680 |
| one query embedding p95 | `query_p95` and `bench_cpu` | 50 ms |
| stall probe: no copy over 16.6 ms, worst 16 ms | `stall_probe` | a stand-in for the compositor (a second process copying 64 KB every 8 ms on the same card), not a real frame |

The GPU rows run through `hrafn-gpu.sh` on the Radeon; the RTX 2060's row (0.8 times its first AC figure) runs on the
laptop on AC. The synthetic stores are made of the fixture's chunk shapes, with every word common, so a keyword list
ranks nearly every chunk: a worst case for the full-text route.

## Settings (design §16)

The settings gates are the five `settings-*` workloads of the table above (`harness/drgnx-perf-settings.el`, which
builds each fixture in the session under a temp config, state and cache directory and puts the environment back).
They are wall clock, so they are reported against their budgets and judged in a pinned run:
`DRGNX_PERF_WORKLOADS='settings-start settings-page settings-prov settings-sync settings-open' bin/drgnx test --container --perf`.
The two gates that are not timings are tests: no provenance watcher sits on a variable that typing writes more than
1,000 times (`test/unit/settings-watch-test.el`), and applying settings adds only the custom loads of the variables it
names to `features` (`drgnx-settings-apply/applying-adds-only-the-named-custom-loads`).

Installing a variable watcher costs about 160 µs: `add-variable-watcher` walks the whole obarray. Provenance installs
one for each managed variable and each variable the static index finds your Lisp setting, once per start, so a
`settings.el` with 100 entries costs 16 ms of the start, and `settings-prov` shows it.

First measurements (2026-11-05, pinned island on the desktop, Emacs 31.1 in the GUI container; wall clock, so a
second run moves by up to 1.5×): `settings-start` 18.8 ms, then 5.7 after the applied-values file stopped being
rewritten at every start, the index file stopped being stat'ed for every setting and the last good copy stopped being
parsed again (budget 2: the rest is the bounded reader's token scan, about 1.8 ms for 200 entries, the per-entry
value check, about 1.7 ms, and the pushes, about 1.7 ms); `settings-page` open 90.6 then 49 ms (budget 100, met), a
search keystroke 209 then 70 ms at most (budget 16: the search itself is at most 32 ms for the first key, which looks
at every setting, then a few ms for the keys that narrow the last result; a forced redisplay of the page was the other
40 ms: the workload's `(redisplay t)' runs the ripe timers first, and the page's view drew every listed row again,
each worked out through provenance, because each search moved the rows' signature; a search now keeps the rows, and
on the island the keystroke went from p50 23.9 / 19.8, max 66.1 / 68.5 ms to p50 12.3 / 12.3, max 26.7 / 29.4 ms, the
worst key now the first key's own search, and the open from 31 to 19 ms); `settings-prov` 114 ms against a plain load of 0.8 ms before, 54 to 78 ms against 2 to 4 ms after provenance
stopped re-judging the file at every write and counting lines from the top for every form (budget 5 %: 97 watchers
installed at 160 µs and more each are most of it, so the gate cannot be met while every managed variable is watched
before the load); `settings-sync` 510 to 860 ms for 200 packages (budget 2 s, met); `settings-open` 3.1 then 2.4 ms per
open added by the workspace and language layers (budget 1: the trust resolution of the shared file's root, about
0.9 ms, and the private file's, about 0.5 ms, run at every open).

Third round (2026-11-05): `settings-start` resets the config layer's state of `settings.el` before each run, since a
start has none, and the file is then scanned and read once for both readers (`drgnx-file--read-share`): 5.2 ms. The
shared file's usable entries and the trust filter's classification are kept per read of the file and state of trust
(`settings-open` 1.3 ms). Opening the page starts the warming in 0.1 ms (`:warm_start_ms`) and builds no search text
(a test holds that); `:open_ms` of 57 ms is the page itself.

Second round: the trust root and state are kept per folder (`settings-open` 1.5 to 1.7 ms, from 2.4), the token scan
steps over plain atoms by regexp (`test/unit/file-scan-fast-test.el` holds it to the full scan's results), a type is
converted once for all the settings that share it, and the applied-values file is read once per start
(`settings-start` 5.1 to 5.5 ms from 5.8: still two reads of `settings.el` by the config layer and the settings
reader, and about 1.9 ms of pushes). Opening the page now builds every setting's search text in idle time (the
workload drains those steps, `:warm_ms` about 30 ms, outside `:open_ms`), so the search of the first key is at most
5 ms (`:key_search_max_ms`, from 32).

Ratatoskr's reader is timed by `crates/core/huginn/tests/timing.rs`: 64 KiB of settings-shaped data, median of 200
reads at most 1 ms. It is `#[ignore]`, run once and alone on a pinned host, optimized:
`perf-exclusive.sh env DRGNX_PERF_CPUS=2 … cargo test --release -p huginn --test timing -- --ignored --nocapture`
(2026-10-24, a pinned host, 2 CPUs: median 0.60 ms, max 4.2 ms for 65,677 bytes).

In CI the `huginn_read` fuzz target runs in `runtime.yml`'s fuzz job, and `ci.yml`'s Nidhogg job builds huginn's `dump`
example so the ERT differential (`drgnx-huginn/differential-fresh-seed`) compares it with Emacs's reader.

## Extensions

The Extensions view's rows are the workloads of `harness/drgnx-perf-extensions.el`, in the form of the settings rows: a
library evaluated in the session builds the fixture under temporary data, config, state and cache directories, times the
real functions against a hub stub that answers from memory, and puts everything back. The four archives are local
directories of `archive-contents` at their 2026-11-06 sizes (gnu 420, nongnu 480, melpa 5,500, melpa-stable 750: 7,150
rows), written by `drgnx-perf-extensions-write-archives`; no network. To write them for a look by hand:
`emacs --batch -l harness/drgnx-perf-extensions.el -f drgnx-perf-extensions-fixture-main [DIR]`
(default `test/fixtures/extensions/full`, written on demand and not committed).

| Workload | What it measures | Budget (`:report-only ext-pass`) |
|---|---|---|
| `extensions-open` | `Open Extensions` to the painted sections (`:rows_drawn`); `:processes` counts processes started; `:alloc` the objects the open and paint allocated, the stub hub's own left out, on the hub's rows and model (`:rows` the patch's lines; needs Sjá) | `:open_ms` 100, `:processes` 0, `:alloc` 136400 (the floor plus 10%). Measured 2026-11-08, pinned: 119930; 2026-11-13: 124036, the floor while the hub client is a Lisp process filter: the model's line (the 200 nodes' JSON as the hub client gets it) about 49,000, the rows' text about 30,000 (each row copied once, its newline with it) and their insert about 29,000, the redisplay of the 404 lines about 29,500, the rest (the class step, timers, the list's params) about 10,000. The Recommended set (in the container about a thousand missing packages) is held by the hub: an open sends only its version |
| `extensions-search` | each key of a search over 7,150 rows, to the painted results | `:key_p50_ms` 8, `:key_max_ms` 16 |
| `extensions-scroll` | scrolling the whole catalog by name (`@sort:name`, pages of 200), per key: the command, the list's own `post-command-hook` and the redisplay; the slices that draw a next page are timed apart (`:slice_max_ms`). A next page a key asks for is answered after the key, as the hub's answer is its own event (the stub had answered inside the key, which put the page's apply into it: 4.7 ms, now 3.2 pinned 2026-11-13); the answer's apply, the stub's build left out, is a slice | `:key_max_ms` 16 |
| `extensions-details` | opening a details page, to its painted rows | `:open_ms` 50 |
| `extensions-progress` | a running job's steps as the hub sends them: `:alloc_event_step` the objects of taking one `exec-progress` event (20 of them), `:steps` the last step taken | `:alloc_event_step` 262. Measured 2026-11-08, pinned: 2073; 2026-11-13: 243 (a step reads no row out of the model and leaves the header; its chip is one `format`) |
| `activate-live` | a job's plan step: repointing the 40 package directories of a running session into the generation that holds the old copies (one walk of `load-path`) | `:activate_ms` 20 |
| `activate-live-new` | a job's end that added a package, as the job layer passes it (`drgnx-extensions-live-after` of `(:status done)`): the new package activated from its own descriptor, the session holding 40 others | `:activate_ms` 20 |
| `install-overhead` | an install's cost beyond the package manager's own, both children run | `:overhead_ms` 3000 (reported on ext4; macOS has APFS clones) |
| `refresh-job` | the catalog refresh from the archives | none (reported) |
| `list-packages-compare` | `list-packages` on the same fixtures, offline: first render, a `package-menu-filter-by-name` keystroke, scrolling (the rows with an "e", as the view scrolls; it had scrolled the few the typed word left, so it never moved: 2.4 ms against the view's 4.8, now 7.1 against 3.1 pinned 2026-11-13), memory | none; `:beats_*` flags say whether the view wins each |

The view draws from timers (`:delay 0`, then slices of at most `drgnx-view-slice`), so a timed form ends with the
harness's settle: it fires the draw timers the view armed through the timer layer's own wrapper until none is left,
draws what is still marked and redisplays. The clock stops on painted rows, never on armed timers.

The rows are provisional: they report and never fail until `DRGNX_PERF_LANDED` names `ext-pass`, the combined gate pass
that judges them. Run them pinned, alone on the perf island:
`DRGNX_PERF_WORKLOADS='extensions-open extensions-search extensions-scroll extensions-details extensions-progress activate-live activate-live-new install-overhead refresh-job list-packages-compare' perf-exclusive.sh env DRGNX_PERF_CPUS=4 bin/drgnx test --container --perf`.

The hub's side is a Rust bench, `crates/hub/ratatoskr/benches/extensions.rs`: `catalog-load` (parse and merge
7,150 rows) at most 100 ms and 15 MB, and `extensions/search` at most 3 ms at the 95th percentile. The 15 MB is what
the hub's cache keeps (the parsed file and the index): live bytes counted by the bench's own global allocator, not
resident memory, which a warm process's arenas hide. It is `#[ignore]`d, and a test whose budget is missed fails;
run it once, optimized and alone on a pinned host:
`perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p ratatoskr --bench extensions -- --ignored --nocapture --test-threads 1`.

The Run and Debug view's hub rows are the bench `crates/hub/ratatoskr/benches/debug_view.rs`:
`debug-step-variables` (the hub's half of a step: lines, model, model diff and rows built again with 300 variables, ten
changed; with the editor's half within 30 ms at the 95th percentile) and `debug-hub-memory` (a 100,000-element list
open to its two chunk levels with one page fetched, its lines, model and rows: at most 64 MB more heap, counted by the
bench's own allocator) and `debug-hub-memory-pages` (every one of its 1,000 pages opened in turn, as `debug/expand`
does: the view keeps the last `PAGE_CAP` = 64 open and lets the rest go; at most 64 MB). Ignored like the others:
`perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p ratatoskr --bench debug_view -- --ignored --nocapture --test-threads 1`.

Recorded runs' hub rows are the bench `crates/hub/skyggna/benches/debug_record.rs`: `debug-launch-snapshot`
(the launch snapshot of a 5,000-file project with nothing changed, at most 150 ms at the 95th percentile) and
`debug-capture` (a stop's capture cut to 64 KB, appended to the run file and flushed, at most 1 ms at the 95th
percentile). It is `#[ignore]`d and measures and prints; run it optimized and alone on a pinned host:
`perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p skyggna --bench debug_record -- --ignored --nocapture --test-threads 1`.

The budget event's hub rows are the bench `crates/hub/stjorn/benches/budget_event.rs`: 30 agents spending ten times
a second under 3 runs and a plan; a scope has at most one `budget` event a second (`budget-event`, 1) and one flush costs
at most 4 ms at the 95th percentile (`budget-event-patch`). Run:
`perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p stjorn --bench budget_event -- --ignored --nocapture --test-threads 1`.

The budget tree's hub row is the same bench's second test, `budget_tree`: 500 scopes, the first page of 200 nodes built
(`tree_scopes` and `node`) within 20 ms (`budget-tree-open`, `:first-page`).

The joint plan forecast's rows are the ignored test `forecast_plan_perf` in `ratatoskr` (`forecast.rs`): 12 plans of 20 tasks drawn
together, the first call within 300 ms (`forecast-plan-miss`) and the cached repeats within 5 ms at the 95th percentile
(`forecast-plan-hit`): `perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p ratatoskr --lib -- --ignored --nocapture forecast_plan_perf`.

Inline values' hub row is the bench `crates/hub/skyggna/benches/debug_inline.rs`: `debug-inline`, a stop's
values for a 2,000-line Python file stopped in a 200-line function with 42 variables, the parse cached (at most 8 ms at
the 95th percentile; the first parse is printed too). It is `#[ignore]`d and measures and prints:
`perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p skyggna --bench debug_inline -- --ignored --nocapture --test-threads 1`.

`debug-fork-start` (a what-if fork's tree restored, its Gleipnir sandbox and adapter started and its program run to
its first stop: at most 2 s at the 95th percentile on Linux) is the live row `debug::tests_fork_live::debug_fork_start`,
ten Python traces in a row. It needs the adapter image with bwrap (`ctr.sh --sandbox`), is `#[ignore]`d as a timing
test, and measures and prints.

Past sessions' warm scan is the bench `crates/hub/ratatoskr/benches/past_scan.rs`: `past-scan`, 5,000 Claude
session files over 100 project folders, one full scan and then 200 scans with nothing changed, each measured in its
thread's CPU time (`getrusage(RUSAGE_THREAD)`); p95 must stay under 4 ms, and no file may be opened. The files are a day old, as most of a real folder is: a folder with a file changed within the hour is read in full every walk (5,000 stats cost about 12 ms of CPU), a cold one only when its mtime moves or every 30th walk. It is `#[ignore]`d
and measures and prints; run it optimized and alone on a pinned host:
`perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p ratatoskr --bench past_scan -- --ignored --nocapture --test-threads 1`.

Tests: `test/unit/perf-extensions-test.el` (every row has a budget and a fixture, the comparison measures both sides).

## Flow

`harness/drgnx-perf-flow.el` holds the Flow plan's rows, measure-only like Extensions: the library is evaluated in the
session, makes each view's buffer and feeds it the rows the hub would send, at the plan's sizes, through
`drgnx-view-apply-patch`, then times the patch applied and drawn. The hub's half of each view is in its Rust tests.

| Workload | Measures | Budget |
|---|---|---|
| `conversation-open` | a 10k-block conversation's last window (200 rows) attached and drawn, median of 5 | 100 ms |
| `conversation-append` | one block inserted after the last, drawn; 120 samples | p95 4 ms |
| `agents-side-stream` | one of 30 agents' cards replaced (its rows only), drawn; 200 samples | p95 4 ms |
| `agents-side-typing` | a composer key's median while the side streams, less its median without | 1 ms |
| `look-reset-3-frames` | Work, the Agents side and a conversation in 3 frames each reset and drawn, median of 5 | 250 ms |
| `budget-page-open` | the 3 meters, their history and the first 100 scopes drawn, median of 5 | 100 ms |

## What typing rebuilds

The status bar is built again when the position or the text changes (every keystroke), but the segments that show
nothing of the text (branch, problems, language, encoding, `misc` ...: `drgnx-statusbar--steady`) are worked out once
per window while their key (epochs, notice tick, mode, encoding, narrowing, layout) holds; `position`, `indent` and
segments of your own run on every build. A window's tab line is kept while its tabs (names, files, modified flags),
width and drawing settings hold. The Buffers list works out its shown buffers once per render, and the palette ranks its
candidates from one read of the history (a hash, a sort of the few ranked, no comparison per candidate).
