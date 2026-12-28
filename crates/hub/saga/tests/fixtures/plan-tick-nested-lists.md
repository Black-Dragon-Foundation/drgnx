### Task 5: carry Task 46

- [ ] Merge `r6-runners-w1` into `task/runners-w2` with `git merge --no-ff -X find-renames`. Resolve
  every hunk by both sides' intent ([[merges-by-commit-intent]]):
  - `runtime/crates/drgnx-ratatoskr` → `crates/hub/ratatoskr`;
  - `runtime/protocol/methods.json` → regenerate (`UPDATE_METHODS_JSON=1 cargo test -p runstav registry`);
  - the `docs/guide/{jobs,runners}.md` hunks → `docs/guide/runners.md`, created here.
- [ ] Fix every `JobSpec` literal added since the base for `role`. Task 46's `runtime_db` migration becomes 13
  (Wave 1's 12 has merged).
- [ ] **Tests:**
  - `update::an_update_from_the_old_name_leaves_only_the_new_links`: both `drgnx` links are there, both old links are gone.
    - [ ] a nested step stays nested.

  A paragraph between two steps stays between them.

  ```sh
  - [ ] a box in a code block is text, never a step
  ```
A line with no indent that follows the block stays where it is.
- [ ] Commit (the merge) `runners: Task 46 (the project registry) carried to the new layout`.
