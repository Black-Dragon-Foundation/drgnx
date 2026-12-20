# Held conformance cases

The conformance run loads only `test/conformance/`. It does not load this folder.

The cases here belong to work that comes later. They are kept so that this work can start from them.

- `extensions/`: the cases of the old extensions view (plugins as rows, the recommended set, module search for
  agents). The extensions system uses them when it starts. Its old view code is in
  `crates/hub/ratatoskr/src/view/extensions.rs`, which no `mod` line compiles. `extensions/REPLACED.md` is the old
  note that switched these cases off.

To use a case again, move it into `test/conformance/` and make it pass.
