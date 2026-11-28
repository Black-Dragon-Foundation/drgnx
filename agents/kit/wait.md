---
name: drgnx-wait
description: How to wait for a long run (a build, a test run, a check): one background command that runs it to the end, no sleep loops. Use before starting anything that takes minutes.
---

# Waiting for a long run

- Start a long run as **one** background command that itself runs the work to the end and prints its exit code, so its
  completion wakes you: `RUN > LOG 2>&1; echo RC=$? >> LOG`.
- Never detach a run (`( … ) &`, `nohup`, `setsid`, `disown`), never look a process up by name (`pgrep`) to wait for
  it, and never loop on `sleep` until a file appears: such a wait never ends when the run dies.
- One wait at a time. While you wait, end your turn; don't check the status in between.
- For progress, follow the log with one filtered stream that stops at the first failure or the end, so a failing step
  reaches you at once.
