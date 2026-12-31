# Language servers

The hub runs language servers and gives their answers to the editor: go to a definition, find references, hover,
completion, signature help, problems, formatting and code actions. A language pack says how its server runs. What the
editor does with the answers is in [questions about the code](code.md) and [completion](completion.md).

## Turn them on

No server starts until you allow servers on this machine:

```
drgnx servers allow          # shows what each server needs; changes nothing
drgnx servers allow --yes
```

Do not allow them on a small or battery machine: a server of a large project takes some GiB of memory.

drgnx installs no server yet. Name the program that you installed by its full path:

```
drgnx settings set servers.each '{"rust-analyzer": {"command": ["/usr/bin/rust-analyzer"]}}' --level user
```

The folder of the project must be a trusted folder (`drgnx trust add PATH`). Each question starts the server of its
file when it does not run. One worktree has one server of each kind.

## See and control them

```
drgnx servers                       # the servers that were asked for, and what each needs
drgnx servers stop ROOT SERVER      # no question starts it again
drgnx servers start ROOT SERVER
drgnx servers limit SERVER MIB      # the memory that the server is expected to need
```

`drgnx doctor` names a server that does not fit into the free memory.

## Memory

The need of a server is the first of these that is known: your `limit`, the highest memory that this hub saw of the
server since it started, the pack's word, and a quarter of the machine's memory. A server starts only when its need is
free. On Linux it runs with a hard limit above its need. A server that goes above its mark starts again one time.

## Settings

All of them are yours; a repository's file sets none of them.

| Setting | Default | Meaning |
|---|---|---|
| `servers.here` | `false` | servers may run on this machine |
| `servers.idle-stop` | 10 | minutes without a use after which a server ends |
| `servers.restarts` | 2 | how often in 10 minutes a server that ended by itself starts again |
| `servers.wait` | 20 | seconds that one question waits for a server that starts |
| `servers.each` | `{}` | by server id: `on`, `command`, `memory` |
| `servers.project-code` | `[]` | the folders whose servers may run the project's own code |

## What a server can do

A server runs in the full sandbox. It has no network. It reads the worktree, the folders that its pack names and its
own folder, and it writes only its own folder. Where the sandbox is not available, no server starts. A file that your
deny list keeps out is not in an answer.

By default a server runs no code of the project. `servers.project-code` names the folders where it may, such as to run
build scripts and macros. Add only a project that you would build yourself.

## Unsaved text

A server sees the text that you did not save yet, so its answers agree with what you see. An agent's question sees the
same text, and its answer says which files were not saved.
