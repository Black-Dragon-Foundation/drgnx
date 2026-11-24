# The viewer: the window, its frames and the UI thread

`drgnx [PATH] [--profile NAME]` opens one window and draws it. This page is how the binary (`app/`) is put together.

## The UI thread

`run::run` owns the UI thread. It opens the shell (`skel::shell::Native` over the Wayland backend), makes the window and
its root layer, and loops:

1. drain the shell's events into the `App` (`frame::App::step`: no I/O, no waits);
2. hand each frame the app commits (`App::commit`) to the raster thread (`raster::Raster::submit`, which never waits);
3. present each picture the raster composed (`Raster::composed`): its damage is copied into the window's buffer;
4. sleep on the shell's and the raster's wake descriptors (`saman::ui::wait_readable`).

There is no timer. With nothing changing the thread never wakes (`idle_window_wakes_zero_times`; the
`viewer_idle` measurement runs the same for 60 s).

The first frame is drawn before anything else is waited on: no hub, no file and no font beyond the UI's.

## Frames

`App::commit` gives a `glitnir::layer::Frame`: one atomic commit of a window's layers. Each `LayerCommit` carries the
layer's committed scene (when it changed), its damage and its properties, and the frame carries the scale generation
it was laid out at. A window gets a frame only when its state changed, it is configured and not suspended, and the
compositor has shown its last frame (`FrameDone`). A frame callback with nothing changed commits nothing.

Every window has one `Root` layer for now. `skel::shell::Window` gives the layer a buffer (`buffer`), shows it at the
next commit (`set_buffer`) and commits every layer at once (`commit`: one `wl_surface.commit` of the root). The other
layer kinds, positions, crops and opacity come on the same traits.

A suspended window (minimised, or hidden by the compositor) draws nothing; the configure that shows it again gets the
next frame, which acks it.

## The raster thread

`raster::Raster` is one `saman` thread named `raster`. It composes each frame into its window's backing
(`glitnir::backing::Backing`: the window's last picture and the damage since) and hands the picture back through a
wake descriptor the UI thread waits on. A frame waiting behind a busy raster is replaced by its window's newer one,
which takes over the damage the replaced one owed (latest wins; `a_newer_snapshot_replaces_a_queued_one`). A frame laid
out at an older scale generation than one already composed for its window is dropped.

A scroll moves the backing's pixels (`Backing::scroll`) and leaves only the exposed band to compose: the result is
byte-equal to a full redraw (`the_composed_pixels_equal_a_full_redraw`, at scale 1 and 2). This shift-and-band path
stays the fallback where the compositor cannot move a layer itself.

The UI thread's step and commit stay under 2 ms at p99 with a raster that never finishes
(`the_ui_thread_never_waits_on_the_raster`).

## Trace points

`trace::trace` logs `process-start`, `first-commit`, `first-presented` and `idle` (target `drgnx::trace`, field
`point`, the `stund` time in `t_ns`) to `<state>/log/drgnx.log`. The tests read them from there.

## Profiles

`--profile dev` (or `DRGNX_PROFILE=dev`) puts every file the editor writes under the profile's folders
(`stig::use_profile`); a development build never touches the installed editor's (`dev_profile_never_touches_the_install`).

## Tests

`app/tests/frame.rs`: the `App` rows drive it with records; the `window::` rows run the binary against `ritari`
(`nh-recorder`) with a temporary HOME and read the compositor's commit log. `app/tests/raster.rs`: the raster thread
with a gated compose. The backing's rows are in `crates/ui/glitnir/src/backing.rs`.
