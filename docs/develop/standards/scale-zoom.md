# Scale and zoom

**The rule.** A view measures in logical units (`kvardi::Lp`); Glitnir draws in physical pixels (`kvardi::Px`). The one
conversion is `Lp::to_px(&Scale)`, which multiplies by the effective scale and rounds half away from zero. Nothing
else multiplies a length by a scale.

**Doing it right.**

```rust
let scale = screens.scale(&window, Some("editor"), None);   // output × app × window × pane × panel
let px = kvardi::Lp(1.0).to_px(&scale);                     // a 1-lp hairline at 1.5 is 2 px, every frame
let rect = glitnir::geom::Rect::at(x, y, w, px);            // Glitnir takes Px, never Lp
```

A length that is not a pixel count (a blur's sigma) is `Lp::to_px_f32(&Scale)`, unrounded. Geometry that rounds by its own
rules (Glitnir's edge snapping, which floors and snaps outward) multiplies through `kvardi::device_f64(logical, scale)`;
that rounding is the open question of moving it into `kvardi`.

**The pointer goes the other way**, also only through `kvardi`: the shell's `DevicePos` becomes a `WindowPos`
(`Scale::window_pos`), and `Scale::lp_at` gives the logical place of the device pixel that the pointer is in, so that
`to_px` and the hit test agree on every edge (see [the window and the pointer](../ui.md#the-window-its-frames-and-the-pointer)).

**Four levels of zoom, and the display's own scale.** `Scale { output, app, window, pane, panel }` and
`Scale::effective()` is their product. Each zoom is kept between `MIN_ZOOM` and `MAX_ZOOM`.

**Zoom levels.** Each level has its own range, and `kvardi` is the only place that knows it: `kvardi::clamp_level(level, z)`
keeps the app (`Level::App`) between 100 % and 200 %, and the window, a pane and a panel between 50 % and 300 %.
`kvardi::step_level(level, z, dir)` moves one 10 % step on the 10 % grid (1.25 in is 1.3, out is 1.2). An app that clamps
a zoom itself has a second clamp: use these. The app's zoom is the setting `ui.zoom`; the editor's zoom commands
(`zoom.<level>-in|out|reset`) change a level and the app applies the action. The window's scale is one durable cell of
`tafl` (`app::displays`, its one writer); a scale change is one layout, and a frame made for an older scale is dropped.

**Several displays.** Each display has its own output scale (mixed DPI is the normal case).
- A window takes the scale of the display that holds most of it (the lowest id on a tie), and lays out once when it
  crosses to another (`Window::layouts`). Moving about on one display lays out nothing.
- The output scale is the one the compositor prefers for the window, in 120ths (`SCALE`), not the display record's:
  Wayland gives a display's scale as an integer (1.25 is 2 there). The display says where the window's zoom is kept.
- A pane's or panel's own zoom is the window's, and it is kept across the move.
- The window's zoom is remembered per display and per window preset, so a window that returns to a display has that
  display's zoom again.

**Enforced by:** the scan rule `no-raw-scale-mul` (a `*` or `*=` with a value named `…scale…` on either side, through
casts, references and parentheses, in the UI crates (`ui = true` in `standards.toml`, and anything under `crates/ui/`) but
`kvardi`; a quantiser's `scale` elsewhere is not a UI scale); the layer rows that keep the view crates (`sja`, `smidja`) off
`glitnir`; and a compile-fail test (`trybuild`) that a logical length does not reach Glitnir. Owner: `kvardi`.
Conformance: `crates/std/kvardi/tests/conformance.rs`.

**Why.** Two roundings of one length (floor in one place, round in another) make a hairline flicker between 1 and 2 px,
and make two panes disagree about where an edge is.
