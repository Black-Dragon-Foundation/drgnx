# The viewer: the window, its frames and the UI thread

`drgnx [PATH] [--profile NAME]` opens one window and draws it. This page is how the binary (`app/`) is put together.

## The UI thread

`run::run` owns the UI thread. It opens the shell (`skel::shell::Native` over the Wayland backend), makes the window and
its root layer, and loops:

1. drain the shell's events into the `App` (`frame::App::step`: no I/O, no waits);
2. present each frame the app commits (`App::commit`);
3. sleep on the shell's wake descriptor (`saman::ui::wait_readable`).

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

## Trace points

`trace::trace` logs `process-start`, `first-commit`, `first-presented` and `idle` (target `drgnx::trace`, field
`point`, the `stund` time in `t_ns`) to `<state>/log/drgnx.log`. The tests read them from there.

## Profiles

`--profile dev` (or `DRGNX_PROFILE=dev`) puts every file the editor writes under the profile's folders
(`stig::use_profile`); a development build never touches the installed editor's (`dev_profile_never_touches_the_install`).

## Tests

`app/tests/frame.rs`: the `App` rows drive it with records; the `window::` rows run the binary against `ritari`
(`nh-recorder`) with a temporary HOME and read the compositor's commit log.
