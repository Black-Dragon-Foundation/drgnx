---
name: drgnx-design
description: Keep each thing's state in one place with one writer, avoid caches that can go stale, and stop patching when the same part keeps breaking. Use before designing or changing anything with a lifecycle (a job, a task, a session, an index, a connection), before adding a cache, and when a part needs its third fix.
---

# Design: one owner per state, fresh over cached, stop patching

## One owner, one writer

An entity with a lifecycle is anything that is created, changes state and ends: a job, a task, a request, a session,
a connection, a build. Each one gets:

- **One store that is its only truth.** A map in memory, a file on disk or a generated document can be a view of the
  store. It is never a second record that has to be kept in step.
- **One state type** (an enum) whose states carry their data, a typed reason (never free text that may be missing)
  and their ways out.
- **One writer:** a single transition function that changes it, in one transaction. Nothing else writes its state.
- **A restart story:** for each state, what a restart restores or ends, read from the store, never from whether files
  exist.
- **A property test** over random sequences of events, restarts included. It checks that every unfinished state has a
  reason, that everything reaches an end (or waits only on a person, with a bound), that a stop works from every
  state, and that a restart is idempotent.

**Smells that mean the state has more than one owner:**
- several maps keyed by the same id;
- each exit path clears a different subset;
- an "unknown" that reads as "done";
- a wait with no reason;
- a cleanup that only some paths run.

When you see one, say so before patching.

## Fresh over cached

In an editor, a stale answer is a wrong answer. Read the store directly by default. Add a cache only when a measurement
shows the store is too slow on that path, and then make it unable to go stale:

- **keyed by version:** looked up by a content hash, an edit stamp or the store's version, so an old entry is a miss;
- **write-through:** updated by the one writer in the same transaction as the store.

Never a time-to-live, a lazy rebuild, a poll or a "refresh later". When an index lags by nature, the read closes the
gap when you ask (it processes the newer edits first), or the answer says that it lags.

## Stop patching

Stop fixing and ask for a design review in any of these cases:
- the same part needs its third fix;
- the same kind of bug shows up twice;
- one thing's state turns out to live in two places.

Name the part and the bugs. Fix the design in one change, with its property test, and delete the old paths in that
change too, with no shims.
