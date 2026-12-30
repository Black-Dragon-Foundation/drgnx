# Accessibility

**The rule.** Every interactive block has a name, and the UI's meaning reaches an assistive technology through one
tree per window. The owner is `greidi` (`greidi::Tree`, on AccessKit). `mynd` builds the tree from its blocks
(`Documents::meaning`).

- An interactive block is a field, a button, or a presentation whose type has a default command. Its name is its
  `.label()`, a field's `.hint()`, a button's label, or its text projection (`greidi::text::name` folds the white
  space). An icon button needs a label.
- The roles come from the block kinds: a text is a label (a heading is a heading), a field a text input, a button a
  button, a `ui.list` a list box and its items list box options, a presentation with a default command a link in flow,
  a button in a row and a tab in its tab form. `.role(Role::Status)` is a polite live region, `Role::Alert` an
  assertive one. `Role::Button` is for a row with a `press` that is one control and no item of a list.
- A list item carries its place in the whole collection (`position_in_set`, from 1) and the collection's length
  (`size_of_set`), not its place among the rows built.
- The focus is the focused block, or a focused list's selected row.
- The meaning is built only while the window's tree is active (an assistive technology listens). With none, it costs
  nothing: `meaning_runs()` stays 0.

The AT-SPI adapter that makes a tree active on Linux is the UI plan's Task 7b. Until it lands, every tree is detached
(`Tree::detached`).

**Checked by.** `crates/ui/mynd/tests/a11y_conformance.rs`: `Documents::unnamed_controls(e, instance)` lists the
interactive blocks without a name. The test builds every document the editor ships in a harness and requires the list
to be empty. It also checks that an inactive tree gets no meaning and that a focused list row carries its name and its
place in the set.

**Why.** A control that a screen reader cannot name cannot be used without sight. One tree, built from the same blocks
that are drawn, cannot drift from the picture.
