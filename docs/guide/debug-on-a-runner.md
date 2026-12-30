# Debug on a runner

A debug session can build and run its program in a job on one of your runners, not on this machine. Breakpoints,
stepping, the stack and variables work as they do here.

## Start it

A debug session starts only in a folder that you trusted, because its `launch.json` names programs that then start.
Trust the folder once, from a terminal ([Trusted folders](agents.md#trusted-folders)):

```
drgnx trust add WORKTREE
```

Then start the session:

```
drgnx jobs debug WORKTREE STAGE[=ROW] [--config NAME]
```

It takes the configuration NAME of the worktree's `launch.json` (else the first `launch` one), starts the session
and prints its id. The debugger's tools and views use that id.

Give `debug/start` the field `on_runner` with a stage of the project file (`.drgnx/jobs.toml`):

```json
{"root": "/path/to/worktree", "config": "launch:0", "on_runner": {"stage": "build"}}
```

The stage's command runs first and builds the program. Its output is in the job's log (`drgnx jobs log J`). Then the
debug adapter starts in the same container, and the configuration's `program` is looked for there.

The job sees the worktree at `/work`. drgnx rewrites the paths in both directions, so `${workspaceFolder}` and your
breakpoints work as written.

An agent starts one with `debug op=start` (`root`, `config`, `stage`), which the matrix row `debug.run` gates:
it asks first, except for a manager or a worker under the Autonomous preset.

## What it needs

- A Linux runner of your own (`mine`) with a runner program that says `debug-stream`. A shared or cloud runner never
  gets a debug job.
- A debug adapter in the stage's image, on `PATH` (for example `gdb` or `lldb-dap`). Without one the job ends at once
  and its log names the adapter.
- `lldb-dap` and `gdb` trace the program, so the stage asks for the runner feature `ptrace` (`features = ["ptrace"]`).
  It is off until you turn it on for the project, on a runner of your own:

  ```
  drgnx runner feature RUNNER ptrace on --project PROJECT
  ```

  While it is off, the start is refused at once with that command, and no job waits.
- With `lldb-dap`, set `"disableASLR": false` in the `launch` configuration. `lldb-dap` turns address randomisation
  off by default, and the job's system call filter refuses that.
- A `launch` configuration with an adapter that speaks on stdio. An `attach` configuration, a compound, a TCP adapter
  and an adapter that drgnx installs on this machine are refused, with the reason.

## What is different

- The `preLaunchTask` and `postDebugTask` of the configuration do not run: the stage builds.
- The job records no pass and reuses none. It does not start again by itself.
- A job that waits at a breakpoint uses no CPU. Its time limit still runs.
- When the session ends, the job stops. When the runner's link is lost, or the hub's jobs service starts again, the
  job stops too.
