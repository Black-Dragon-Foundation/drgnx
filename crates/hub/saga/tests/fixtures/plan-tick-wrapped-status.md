### Task 4: scale, zoom, displays and input

**Status:** open — Batch 1; stopped after Task 3 for the runners; refreshed
2026-12-07 to today's `kvardi`, `lykill` and `tafl`.

**Files (refreshed):**
- `app/src/{displays.rs, zoom.rs}`;
- `crates/std/kvardi/src/lib.rs`: the per-level clamp (`kvardi` owns zoom ranges; no second clamp in `app`);
- `crates/ui/skel/src/wheel.rs` (from `G/scroll.rs`, with the old display types replaced by
  `skel::event`; port it again from the source, the old draft is gone).

**Interfaces (produced):**
- `Displays::on_event(&mut self, ev: &skel::ShellEvent) -> Option<ScaleChange>`. It feeds `kvardi::Screens`
  (`set_display`, `remove_display`, `place`).
- `ScaleChange { gen: u64, scale: kvardi::Scale }`.

- [ ] **Tests** ([K-gui], `ritari` with two outputs at 1.0 and 1.5):
  - `a_window_moved_to_the_1_5_display_draws_hairlines_at_2px`;
  - `one_relayout_per_crossing` (a layout counter);
  - **Review Focus 1:** `a_scale_change_mid_frame_drops_the_stale_frame`;
  - (refreshed) `the_scale_cell_has_one_writer_and_survives_a_low_durability_flush` (the cell's revision
    moves only on a `ScaleChange`); `two_windows_keep_their_own_scale`;
    `a_zoom_setting_change_applies_at_once` (`skipan` override → `Settings::watch` → one re-layout);
- [ ] **Mutation m4** (a candidate; run it only if the red did not prove the row): `Displays` takes the first display
  entered instead of the one holding most of the window, and the spanning row goes red.
- **(revised)** Each `ScaleChange` is written into the per-window durable scale cell above; it also re-lays out
  the frames.
- [ ] Commit `app: displays and zoom on kvardi (per-display scale and memory, four levels); skel: the wheel
  accumulator; lykill: keys from skel`.

---

