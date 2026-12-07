# Streams: the event record (`skra`)

`skra` is the record of every edit: the event format, the framing, the append-only segment log, the editor's
per-document journal, checkpoints and the open path. It depends on no SQLite and no hub crate, so the UI side may use
it. (The streams service itself, `spor`, comes later and builds on it.)

## Format

Format 1. A record is a payload in a frame.

**Frame:** `len: u32 LE | crc32(payload): u32 LE | payload | len: u32 LE`. The trailing length lets a reader walk a
log backwards. A frame that is cut short, whose two lengths differ or whose CRC fails ends the log: it is a torn tail.

**Payload:** a varint format version (`FORMAT_VERSION = 1`), a kind byte (`1` event, `2` snapshot, `3` seal), a flags
byte (bit 0: redacted), then the fields. Integers are LEB128 varints; strings and paths are a varint byte length and
the bytes. A payload of another version is `Kind::Invalid`: there is never a second reader.

**Event:** `id` (a 16-byte writer and a varint seq), the task (none, or the id), `time_ms`, the parents (a tag: same
writer as the event, or another writer and its 16 bytes; then the seq), and the op:

| Tag | Op | Fields |
|---|---|---|
| 1 | `Insert` | doc, char pos, text |
| 2 | `Delete` | doc, char pos, char len, the deleted text (for undo) |
| 3 | `Rename` | from, to |
| 4 | `Create` | doc, path, bytes flag |
| 5 | `Remove` | doc |
| 6 | `Redact` | target event |
| 7 | `Conflict` | doc, base version, the two sides' events, the line range |
| 8 | `Resolve` | the conflict, the events kept |

An event with no task goes to the trunk. A conflict is data in the log, kept until a `Resolve`.

**Snapshot:** the version and the documents' text at it (checkpoints). **Seal:** the hub's Ed25519 signature over a run
of events.

**Redaction:** text fields carry their char count first. `redact_payload` zeroes the text bytes in place and sets the
flag, so the frame keeps its length and the CRC is the only thing to rewrite; a redacted text decodes as that many
U+FFFD chars.

`decode` never panics: bytes that are no record are `Kind::Invalid`.

## The segment log and the journal

A `Segment` is one file of framed records, opened by `eitri::open_append` (a link at its path is refused). `append`
returns the record's offset at once. The frame goes to the process's one syncer thread (`skra-syncer`), which writes
and `fdatasync`s when `BATCH` (256) records are waiting or `BATCH_WAIT` (4 ms) after the first. It blocks on its queue
when idle: no idle wakeups. A crash loses at most the last batch. `Segment::open` cuts a torn tail. `sync` waits until
everything queued is on disk (shutdown, a save, tests; the editing path never calls it).

The `Journal` is the editor's per-document journal: `<root>/<doc as 16 hex digits>/NNNN.seg`. **The editor is its one
writer**: it appends, rotates (at 8 MiB) and removes. The hub only reads it (`Journal::read_from`) and keeps the
position it took in its own store. `retire_upto(taken, saved)` removes whole segments only when the hub took all of
them and the document is saved or closed, and never the segment being written. A reader that holds the file open and
reads nothing never slows the writer.

## Checkpoints and the open path

Every `CHECKPOINT_EVERY` (128) events of a document a checkpoint is made: a snapshot record in the log (`Text`), or,
for a huge document that was saved, the saved file itself (`File`, with its modification time and length). The index
of checkpoints belongs to the stream store; the open path asks it through `IndexSource`. `open_document` reads the
checkpoint and replays at most 127 events after it. A `File` checkpoint whose file changed since the save opens as
`Kind::Conflict`: the git bridge ingests the change.
