# The clipboard's pieces (`skra::pieces`)

A piece is a text that the user copied, cut or killed, or that came in with a paste from another program. `PieceLog` keeps
the list of the pieces and their files. It is the one writer of both, and it belongs to one thread that may wait for the
disk. The user is the only reader: no agent, extension or wire method gets a piece.

## One piece

Each piece has an id that is used once: 12 random bytes of the program's run and a number. Its state is one of `Kept`
(the limits can take it), `Pinned` (only the user can take it) and `Gone` (with the reason: you, age or size).
`PieceState::transition` is the only way from one state to another, and `Gone` has no way out. A deleted piece that is
brought back is a new piece with a new id, at its old place, with its name and its pin.

No text is in the list twice. A copy of a known text gives its piece a new use (time, place) and puts it on top. A paste
of a known text changes the time only: it is the editor's own clipboard that comes back, and it says nothing about where
the text is from or if the disk may have it.

`Keep::Memory` is for a text that the disk may not have, or not yet: a copy from a file that git ignores, or from a file
whose private state nobody knows. `PieceLog::keep` writes it when the answer is that it is not private.

## The files

The folder (`<state>/text-history/pieces`, mode 0700) has a `lock` and the parts `00000001.pieces` and on (mode 0600),
each about 4 MB. A larger piece has a part of its own. A part is a sequence of frames, as in the journal
([streams](streams.md#format)). The first is the head (`drgnx-pieces`, the version, the number of the part). The others are
records:

| Kind | Record | Fields |
|---|---|---|
| 1 | `Added` | id, use, text |
| 2 | `Top` | id, use |
| 3 | `Gone` | id, why |
| 4, 5 | `Pinned`, `Unpinned` | id |
| 6 | `Named` | id, name (empty: no name) |

A use is the time, how the text was taken, where it is from, and the bytes that each cursor gave. A record of an unknown
kind is skipped and kept. A new kind that holds text of the user needs a new version, because an older drgnx could not
delete it. A log of a higher version is not read and not written.

A new record goes to the end of the last part, with one sync. These rules keep a deleted text deleted:

1. An id has one `Added` record, ever.
2. **The user deletes a piece.** Each part with its text or one of its names is written again without them. An earlier
   piece with the same text, which a limit took, goes in the same step. Only then the delete answers. When it fails, the
   piece stays in the list and the error says why.
3. **A limit takes a piece.** The log gets a `Gone` record. A part is written again when half of it is dead; the last part
   only when it has more than 64 KB of dead bytes. A start takes each text above its age out of the files at once. A
   `Gone` record leaves its part only when no part has the text of that id, else the piece would come back.

A part is written again in four steps: write `N.new`, sync it, rename it over the part, sync the folder. All new files of
one delete are whole before the first rename, so a full disk changes nothing. A crash leaves the old part or the new one.

## The limits

1,000 pieces, 64 MB of text and 30 days since the last use; one piece has at most 16 MB. They are looked at when a piece
comes, when they change, and at a start. There is no timer. A pinned piece has no age and no limit takes it, but it counts.
The newest piece stays also when the pinned ones alone are above a limit.

## When the disk does not take a piece

The list always has it, and `PieceLog::no_disk` says why the disk has not:

- `Trouble`: a write failed, for example on a full disk. The records wait in memory, and the next write begins with them.
- `OtherProgram`: another drgnx has the lock. This one keeps its pieces in memory until it ends.
- `Newer`: a newer drgnx wrote the log.

At a start a half-written record at the end of a part is cut off (`cut_bytes` says how much), and a left `N.new` is removed.
