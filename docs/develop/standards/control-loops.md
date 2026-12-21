# Control loops

**The rule.** An adaptive operation is a control loop. Every control loop has the same five parts: one look that makes
the facts, one pure `step`, one owner of the state, one executor of the actions, and one trace of the reasons. A loop
that does not have these parts is a finding. Owner: `styri` (*stýri*, the rudder).

## What counts as an adaptive operation

An operation is adaptive when it changes what it does from what it measured or from what failed before:

- It starts, holds, slows or stops work from a pressure, a free amount or a queue depth (the allocator controller, the
  disk guard, the back-pressure on a store writer).
- It changes a size, a rate or a count from a measured time (embedding batches, jobserver tokens, frame budgets).
- It tries again after a failure, with a wait that grows (redial, reconnect, the retry of an end).
- It orders or places work from estimates (the hub queue, placement, the merge order).
- It removes or keeps items by value or age (the disk passes, the history prune, retention).

These are not control loops: a fixed deadline that ends one request, a parse, a pure lookup, a user's schedule that runs
one fixed thing, a loop that waits for one event and then does one fixed thing.

## The one shape

```text
event ──► look (one read of every signal) ──► Facts
                                               │
state ──► step(state, facts, event, targets, settings) ──► (state', Vec<Decision<Action, Reason>>)
                                               │
                    owner commits state' ◄─────┤
                                               ▼
           executor: act ─► check ─► record (only if the act took); a failure goes back to step as an event
                                               │
                              trace: each decision with its reason ─► `jobs why` / the loop's view
```

1. **The look.** The owner reads each signal one time for each event and puts the result in one `Facts` value. Every
   rule in `step` reads the same `Facts`. Nothing in `step` reads a signal again.
2. **The step.** `styri::Loop::step` is a pure function. It gets the state, the facts, the event, the targets and the
   settings. It gives the new state and a list of `styri::Decision`s. It has no clock (time comes in `Facts` or `Event`
   as `u64` ms), no file, no socket, no lock, no `async` and no `&saman::Blocking`.
3. **The owner.** One owner holds the state of the loop and is its one writer: it commits the state that `step` gave.
4. **The executor.** The owner does each action through one act-check-record executor (the shape of `Serve::acted`). The
   act runs on a blocking class. Only an act that took changes a record. An act that failed changes nothing, and the
   owner gives `step` an event that says so. The record never says what the world did not do.
5. **The trace.** Each decision carries a typed reason with its numbers. The owner keeps the last decisions in a bounded
   trace, and the view of the loop shows them (`jobs why` for a runner loop).

## One owner of the state

- The state of a loop has one store: the memory of the owner, or a record that the owner writes.
- A count or a cooldown that belongs to an entity is in the record of the entity, not in the loop. The loop reads it in
  `Facts` and changes it only through an action.
- A restart builds the state from what the world shows, never from a saved copy of the loop's state.

## One signal source

- A signal is a value that the kernel, a device or a peer gives: a PSI counter, `statvfs`, the power state, the measured
  time of a call, a queue depth.
- Each signal has one reader in each process. The reader reads it one time for each look and gives the value to every
  loop of the process. Two loops never read the same file.
- A pressure is the growth of a PSI `total` counter over a window of at least 2 s, never `avg10`.
- The measured time of a call (the renames of a merge, a GPU submit, a commit) is a signal too. The code that does the
  call measures it and gives it to the loop as an event. The loop never times a call itself.
- If a machine has no source of a signal, the look says so as a fact, and the loop has a written rule for that case. It
  never guesses a value.

## Events, not timers

- The loop runs on events: a frame, the end of a job, a commit, a change on the bus, a measured call time, an act that
  failed.
- A timer is allowed only where no event can exist, with the typed reason of [state](state.md) at the call. `step` arms
  a timer only as an action, one-shot, with its deadline in the state.

## Limits and steps are settings

- Each limit, step, window, cap, count and factor of a loop is a `skipan` key with a kind, a default and a doc. The
  owner reads one snapshot for each event and gives it to `step` as `Settings`. Runner loops use the `jobs.*` family.
- The targets (the levels at which the loop holds the system) are one table, the only store of those levels.
- A constant in the files of a loop is only a value that no user can change with sense: a protocol or kernel value, a
  unit conversion, a mathematical bound.

## Hysteresis

- Each threshold that moves a loop between two states has two levels: `styri::Band` (`enter`, `leave`). It has no
  constructor with one level: `Band::new` refuses two equal levels, also when a setting gives them. `Band::holds(was_in,
  value)` moves in past `enter`, out past `leave`, and stays where it was between the two.
- A growth and a cut use different steps. Both are settings.

## A reason on every decision

- `step` returns `Decision<A, R>`. `Decision::new(action, reason)` is the only constructor: an action with no reason does
  not compile.
- A reason is a typed enum with the numbers that made it, not free text. It implements `styri::Reason`: a short code
  (for logs and tests) and words (for the user).
- A decision that holds work (a hold, a wait, a refusal) is a decision too, and it carries a reason.
- The view reads the trace of the owner. It does not compute the reason again.

## Tests

Each loop has these tests in its crate: rule tests for each rule of `step` on built `Facts`; property tests over random
traces of events for its invariants; a simulation that runs the loop over a mix like real work on a virtual clock, with
the same `step` as the product; a fault test of the executor (an act that fails, a restart in the middle). A loop test
never sleeps.

## Doing it right

```rust
impl styri::Loop for Settle {
    type State = State; type Facts = Facts; type Event = Event; type Action = Action; type Reason = Reason;
    type Targets = Targets; type Settings = Settings;
    fn step(s: &State, f: &Facts, e: &Event, t: &Targets, k: &Settings) -> (State, Vec<Decision<Action, Reason>>) { … }
}

// The owner, on each event:
let facts = self.look(b);                       // one read of every signal
let (next, decisions) = Settle::step(&self.sched, &facts, &event, &targets, &settings);
self.sched = next;                              // the one writer commits
for d in decisions {
    self.trace.push(&d);                        // the reason, for `jobs why`
    self.acted(d);                              // act, check, then record; a failure comes back as an event
}
```

The first loop in this shape is the output pool's settle scheduler (`forseti::settle`, [sleipnir](../sleipnir.md), "The
settle scheduler").

**Enforced by:** the types (`Decision::new` takes a reason, `Band::new` takes two levels) and the conformance test. The
scanner rules of the standard (`loop-row`, `loop-step-pure`, `loop-fixed-const`, `loop-one-executor`, `loop-reason`,
`one-backoff`, `one-signal-reader`) come in the standards batch that adds `[[control_loop]]` rows. Owner: `styri`.
Conformance: `crates/std/styri/tests/conformance.rs`.

**Why.** Each adaptive operation that was written in its own way kept its own copy of a signal, a constant that no one
could change, or a decision that no one could ask about. One shape makes each loop testable, its limits settings and
its reasons visible.
