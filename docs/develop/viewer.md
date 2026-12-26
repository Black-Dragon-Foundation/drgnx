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

What the window draws is `draw::window_scene`: the gap, the three cards and the project's name in the title row, as
`glitnir` primitives committed into a scene. `drgnx scene` calls the same function and composes it the same way
(`glitnir::backing`), so a scene is the live window's picture (`the_live_frame_path_equals_the_scene`, at scale 1 and 2
against `ritari`). The root layer's damage is what differs from the window's last frame (`draw::damage`: the old and new
bounds of each primitive that changed, by id; all of the window for its first frame). A change that draws the same scene
is no frame, unless a configure waits for its ack. A theme change (`ui.theme`, through `skipan::ThemeSwitch`)
draws every window again at once. When the shell hands out a buffer that does not show the last frame (its `age` is not
1), the whole picture is copied into it; the damage sent to the compositor stays the frame's own. A frame that could not
be shown is drawn again whole.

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

The UI thread never waits on the raster: 600 steps, commits and submits return while the raster holds a frame it never
finishes (`the_ui_thread_never_waits_on_the_raster`). The test reads a state, not a clock: a UI step that waited would
need the test's watchdog to open the raster's gate, and the test fails on that mark.

## Displays, scale and zoom

`displays::Displays` is what `App` asks for every window's scale. It feeds the shell's output, enter, leave and scale
records into `kvardi::Screens` (the one store of the displays and the zoom memory) and writes the result into one
durable `tafl` cell per window, `State<kvardi::Scale>`. It is that cell's only writer; the documents read it. A window's
display is the output it entered whose scale is the compositor's preferred scale for it (Wayland gives no position);
with none preferred, the lowest id. A `ScaleChange { window, gen, scale }` comes out only when the cell's value changed,
so a crossing is one layout, and `App::commit` stamps each frame with the window's `gen`: the raster drops a frame laid
out at an older one.

Zoom commands (`zoom.pane-in|out|reset`, the same for `window` and `app`; `app/src/zoom.rs`) return their action and
`App::command` applies it. The app level is the setting `ui.zoom` (1.0 to 2.0): the command writes an override of it and
`App::poll_settings` applies the change from `Settings::watch`, one layout for the change. The hub's writer replaces the
override later (the settings route).

`skel::wheel::Wheel` turns scroll records into whole notches (120 to a notch, the fraction carried, reset on a new window,
source or direction) or pixel deltas.

## Window frames

`glitnir::frames` draws the base layer: the panes' cards on the gap. A card has the `r-card` radius (10 lp), sits 6 lp from
the next and from the window's edge (`tile_row` lays a row out so), has a hairline edge (`border-subtle`, the focused card's
is the `focus` colour) and a soft shadow. Every length goes through `Lp::to_px`, every colour is a `mot` token. The primitive
ids are stable (`card << 8 | part`). `app::frames` holds the look's window (explorer 248 lp, editor, agent panel 392 lp).
The live window draws them (`App::commit`), with `frames::background` (the gap under everything) and `frames::title_text`
(the project's name in `ui-strong`, `fg`, 40 lp from the left: the look's padding, the project's mark and its gap) until
the title row is a document.

`skel::csd::Csd` is the decoration's geometry: an 8 lp shadow margin, a resize band of that margin and 4 lp inside the
content's edge, corners 16 lp long, and the cursor each grab shows (`cursor`). It draws nothing; the window's buttons are
commands of the title-row document.

## Scenes

`drgnx scene NAME --out DIR [--scale 1|2] [--theme dark|light|hc]` draws a scene off screen at 1440 by 900 lp and writes
`NAME.png` and `NAME-facts.json` (the scene's size, the gap and the radius in pixels, and each card's rectangle). The scenes
are `window-dark`, `window-light` and `window-hc`: the frames and the title text of a window with no project (`drgnx`),
drawn by the live window's own `draw::window_scene`. The `palette-dark`, `palette-light` and `palette-hc` scenes are the
same window with the palette open over it and `open` typed in its field.

The `start-ready`, `start-waiting` and `start-no-gpu` scenes are the start page of a hub that answers, with recent
projects and what indexing runs on. The `explorer-ready`, `explorer-at-work` and `explorer-paused` scenes are a project
with its Explorer (folders, a long name, change marks, an empty folder) and the index in that state, which the status
bar says. The state of these six is made up in the editor's own stores (`scene/made.rs`): no hub, no file.

## Trace points

`trace::trace` logs `process-start`, `first-commit`, `first-presented` and `idle` (target `drgnx::trace`, field
`point`, the `stund` time in `t_ns`) to `<state>/log/drgnx.log`. The tests read them from there.

## Profiles

`--profile dev` (or `DRGNX_PROFILE=dev`) puts every file the editor writes under the profile's folders
(`stig::use_profile`); a development build never touches the installed editor's (`dev_profile_never_touches_the_install`).

## Tests

`app/tests/frame.rs`: the `App` rows drive it with records; the `window::` rows run the binary against `ritari`
(`nh-recorder`) with a temporary HOME and read the compositor's commit log. `app/tests/raster.rs`: the raster thread
with a gated compose. The backing's rows are in `crates/ui/glitnir/src/backing.rs`. `app/tests/displays.rs`: the scale and
zoom rows, driven with records on two outputs at 1.0 and 1.5. `app/tests/scene.rs`: every scene at scale 1 and 2.
`app/tests/first_frame.rs`: the live window's frame (resize, theme, damage) and, against `ritari` with an output of
1440×900 at scale 1 and 2, the output's pixels (`snapshot`): three cards on the gap, the title text, and byte-equal to the
scene. The rows wait on the recorder's `wait` (`for: commits` for the editor's first frame, `for: ack` with the serial of
their `configure` for the frame drawn for it), so a loaded machine slows a row and never fails it; a size match alone is
no proof that the frame holds the whole scene. `app/tests/kwin.rs`: the real window under KWin presents and idles (KWin has no screen grab in the GUI image).
`crates/ui/glitnir/tests/frames.rs` and `crates/ui/skel/tests/csd.rs`: the cards' pixels and the resize bands.
