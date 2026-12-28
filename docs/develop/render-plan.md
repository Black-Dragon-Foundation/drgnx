# The render plan

Per window, per frame and per layer, the render plan (`glitnir::plan`) decides which unit brings a change to the
screen: the compositor (`Unit::Compose`), the CPU raster (`Unit::Cpu`) or the GPU (`Unit::Gpu`, the `logi` crate).
The design is in the Living Document UI spec, section 14.

## The rule

- A change of a layer's properties only (a move, a crop, an opacity) is composed: by the OS compositor when it can
  move the layer (subsurfaces and a viewport, `skel::layer`), else by the GPU when it is awake, else by a shift of the
  CPU buffer. Nothing is rastered.
- Any other change has two costs, in nanoseconds, from the `CostModel`:
  - `cpu = a·damaged_px + b·glyphs + c·path_px`;
  - `gpu = (asleep ? wake_cost : 0) + u·upload_bytes + d·prims` (the upload is the damage's pixels, 4 bytes each).
- The GPU takes the change when:
  - an effect needs it (a blur wider than `BLUR_GPU_RADIUS`, 8 px, over more than 10 % of the layer); or
  - the layer is promoted; or
  - `gpu < cpu` and `cpu` is over half the frame budget.
- `render.gpu = never` keeps every change off the GPU and never asks for the device; `always` sends every rastered
  change to it once it is ready.
- Only an effect, a promotion or `always` wakes a sleeping device: the plan asks for a wake once (`Plan::wakes`) and the
  CPU does the work until the device is ready. The cost rule (the third case) takes a device that is awake, and never
  wakes one: a costly change that comes once (the first frame) is the CPU's, and the editor stays at zero wakeups
  when idle. The first frame never waits for the device.
- An effect that cannot hold the frame rate on the unit at hand is not run: the change lands at once, without it
  (`Plan::effects_dropped`). On the CPU a blur costs about 12 pixel writes per damaged pixel (the backdrop blur's
  passes).

## Layers on the compositor

`skel::layer` puts a window's layers on the OS compositor (`skel::shell::Native`, `wayland/oslayer.rs`):

- Each layer is a sync subsurface of the window with a `wp_viewport`; positions, crops and opacity go out with the
  window's next root commit, so they apply at once with it.
- `layer::tiles`: a column of opaque bands about 256 device px tall. A scroll moves and crops them (Wayland does not
  clip subsurfaces) and recycles the bands that leave; only the rows a scroll exposes are rastered. A buffer the
  compositor still holds is never written: it is copied first.
- `layer::caps`: four corner-cap layers above the tiles keep a card's rounded corners while text scrolls under them.
- `layer::shadow`: a floating layer's shadow is a nine-slice (`glitnir::shadow::NineSlice`), drawn once and stretched.
- `layer::pace`: each window paces on its own frame callbacks and `wp_presentation`, so two windows on 60 Hz and 120 Hz
  outputs each run at their own rate.
- At most `MAX_OS_LAYERS` (24) OS layers a window; past it, the layer that moves least is drawn into its parent.
  Without subcompositor or viewporter there is one surface, and the viewer shifts and draws bands.

There is no scene tree and no publish path: the host's frame is `glitnir::layer` commits, and the shell presents them
inline on the host's thread. A reconnect makes the windows again, and when the host takes `RECONNECTED`,
`shell::Native` makes each window's OS layers again (`Layers::remake`): new subsurfaces under the new surface, in id
order so a parent comes before its children; new `wl_buffer`s from the layers' own memfds, every one free; and their
position, opacity, crop and shown buffer sent again. They show with the window's next commit. A layer whose objects
cannot be made on the new connection is drawn into its parent from then on.

Wayland has no child windows (`child_new` with the child kind is `Unsupported`): a window's subsurfaces are its OS
layers only.

## Promotion and demotion

`plan::hysteresis`: a layer that animates for 3 frames in a row is promoted, and its changes go to the GPU; a promoted
layer that is still for 500 ms is demoted. `Plan::next_due` says when the next demotion is due, so a timer runs only
while a layer is promoted. On battery the wake cost counts 4 times.

Every GPU raster is read back into the layer's own buffer, so the CPU's buffer is always current: a demotion rasters
only the damage (`Plan::redraw_px` is 0).

## The cost model

- At the first start the editor calibrates the CPU terms (`a`, `b`, `c`) on the work pool within 5 ms
  (`plan::calibrate`: three timed probes, the fastest repeat of each counts). `a` is a row fill's pixel, `c` a pixel whose
  coverage is calculated. The GPU terms keep their defaults.
- The model is kept in the state folder as `render-model.txt`, one `key = value` a line, and read at every later start
  (`app/src/render.rs`). A file with a value missing or not positive is calibrated again.
- `Plan::observe` moves the terms of the unit that ran toward what it measured (an EWMA, weight 0.1, each sample
  clamped to 0.25 to 4 times the estimate).

## The GPU

The `logi` crate is the GPU unit. Its one state is `logi::State`: `Asleep`, `Waking`, `Ready` or `Off { why }`; the
device exists only while `Ready`.

- No device is made until the plan asks for one (`Gpu::wake`). It is made on the work pool (a blocking task), the
  integrated GPU first (low power), then a discrete one, then any other (lavapipe in the check image). `wake` never
  blocks, and until the device is ready `raster` and `blur` answer `unavailable`: the CPU draws.
- The device goes `IDLE_DROP` (2 s) after its last work (`Gpu::tick`); the next need wakes it again.
- A device or driver failure (a lost device, an uncaptured error, a timeout, a panic out of wgpu) turns the GPU off for
  the session with one `tidindi` notice (key `logi.gpu-off`, life `session`).
- What it draws: quads with a radius (the same signed-distance coverage as `glitnir::prim`), and the backdrop blur,
  pass for pass as `glitnir::blur::Backdrop` runs it on the CPU (the 4×4 average, three boxes each way at ¼
  resolution with the same integer arithmetic, the bilinear lookup), so a layer looks the same whichever unit drew it.
  A list with any other primitive is `refused`, and the CPU draws it. `glitnir::blur::geometry` gives both units the
  same area and radii. Every result is read back into the layer's buffer.
- The kernels are WGSL compute shaders in `crates/ui/logi/src/kernels.wgsl`; each draw is one submit, waited for.
- The measured gates are `logi`'s benches (`cargo bench -p logi`, each a `vag` report): `plan_oracle` draws each
  frame of a mixed script on both units and holds the plan's choice wrong in ≤ 10 % of the frames; `ui_gpu_effect`
  runs the palette's 300 ms blur-in and holds that it ran on the GPU, that the layer is demoted after it, and that the
  device is gone 2 s after the last GPU work.
- The tests that drive lavapipe (`logi`'s `gpu` tests) run one at a time (`.config/nextest.toml`, test group
  `lavapipe`): each device starts a thread per core, so several at once wait for a core past the 10 s bound of a run.

### In the editor

The editor's raster thread (`app/src/raster.rs`) paints each picture straight into the buffer that the compositor reads.
There is no picture beside it and no copy on the way. Three names are used here and in the code (`glitnir::pool`):

- the **source** is the buffer that the window committed last: the next picture is made from it;
- the **target** is the buffer that the next picture is painted into;
- the **leases** are a counted hold on the memory of both, for the whole paint.

One picture goes this way:

1. `run::submit` asks for the target of a window that has something to draw (`skel::shell::Window::target`), before the app
   builds the frame. There are three answers:
   - **A buffer.** The app builds the frame.
   - **No buffer is free** (`None`, `ShellError::Busy`). There is no frame and no message: the window stays as it is, and
     the compositor's next release wakes the loop. The frame that is drawn then shows the newest state.
   - **An error**, with its reason. A frame that the app cannot build is one too. The log has the error, the editor goes on,
     and the window is drawn at a later chance. Before the first picture there is nothing that the user can see, so the
     editor ends with the error.
2. The raster thread writes the parts of the target (`glitnir::paint::Parts`), each pixel once at most:
   - **moved**: the panes that a scroll moved, from the source;
   - **owed**: what changed in the pictures since this buffer was on the screen, from the source, without the moved panes
     and the painted parts;
   - **painted**: the damage, from the scenes.
3. `run::present` commits the buffer with the damage. Each other buffer of the window owes this damage from then on.

**The states of a buffer.** `glitnir::pool::Pool` is their one owner. The shell has one for each window, on the UI thread.

| State | Its pixels | Who writes them | What ends it |
|---|---|---|---|
| free | known, or not | nobody | the pick for the next picture |
| target | not known from the first write on | the raster, through the leases | the commit, or the leases come back unpainted |
| held | known; an older one owes the damage since | nobody | the compositor's release |

The rules that keep a damaged picture off the screen:

- **The target is never the source**, also when the compositor gave the source back early. A window has three buffers at most.
- **A picture that was begun and not committed leaves unknown pixels.** The buffer owes everything then: its next picture
  copies or paints all of it. Only the commit makes the pixels known.
- **The memory stays until the last lease ends.** A window that closes, a new size, a lost connection or the trim of idle
  buffers can end a buffer while the raster writes into it. The mapping is counted apart from the `wl_buffer`
  (`skel/src/wayland/shm.rs`), so the raster's memory goes with its leases.
- **An answer counts only for the target that is open.** The connection can go during a paint: the buffers of that picture
  go with it, and its answer shows nothing. The new connection's first picture is whole.
- **A new size during a paint** does not lose the picture: it is shown, and the next one has the new size. A new scale does
  lose it (its text has the wrong size), and the next picture is whole.

macOS has the same rule for the choice, the age and what a buffer owes (`glitnir::slots`), with two exceptions that
`slots::Rules` names: it may write into a held buffer after a wait, and into the newest one when it is alone. Its shell keeps
a picture of its own and copies from it.

The raster thread also holds the plan and the GPU (`raster::Units`, made in `app/src/run.rs` with the stored cost model). For
each frame with damage it builds the change (the damaged pixels, the glyphs and the primitives of the window's layers) and
asks `Plan::decide`:

- `Unit::Gpu`: each layer's list goes to `Gpu::raster` per damaged rectangle; a list the GPU refuses, or a failure, is
  drawn on the CPU, by the raster thread alone. The time goes to `Plan::observe` for the unit that drew.
- A wake the plan asks for starts the device on the work pool; the CPU draws until it is ready.
- The device's drop timer exists only while the device does: the raster thread's wait is bounded by
  `Gpu::drop_due` while it is `Ready`, and calls `Gpu::tick` when that time comes. Without a device it waits for frames
  only.

### Bands

A large picture is painted by several threads (`glitnir::paint::paint`). The bytes of the picture are those of one thread,
wherever the cuts are (`crates/ui/glitnir/tests/bands.rs`).

1. **The raster thread prepares.** For each damaged part it finds the items to paint. Then it takes hold of the glyph masks
   (`glitnir::masks`): the atlases are locked for that moment only.
2. **The target is cut into bands** from edge to edge. The cost of each row is estimated from counts, and each band gets
   about the same cost. A cut moves up or down by up to a third of a band to the row where it passes through the fewest
   items. A band is a slice of its own of the target's memory, so two threads cannot have the same row.
3. **The threads take the bands**, one after the other, the raster thread too. They are the process's crew
   (`saman::crew::Crew`), which all windows share. A thread that is slow, or that comes late, holds up one band only.

**How many threads** (`glitnir::paint::Painters`): one for each 3M pixels of work (about 0.4 to 0.7 ms of a core), where a
glyph counts as 800 pixels and a pixel of a shadow, a path or an icon as 4. Drawing does not take cores from other programs for
less. A page of text at 1080p is about 4.5M and has one thread, one at 1440p is about 7.5M and has two, and one at 4K is about
17M and has four. A scroll of one line copies the rest of the page: it has one thread, and two at 4K. A cursor, a letter or a
line of text always stays on the raster thread, with one band. There are at most 4 threads, and at most half of the cores: a
machine with two cores paints with one, and a laptop keeps cores for its compositor. With more than one thread there are
about 6 bands for each. The choice does not depend on the battery: the same work on fewer cores takes longer, and nothing
runs between the pictures. The helpers have the priority of the raster thread, which waits for the last band.

**The glyph masks.** The layout looks up each glyph in the atlases anyway, and it leaves the place of the mask in the run
(`TextRun::masks`, `stafr::place_masks`). The place is good while the atlas has cleared no page since then (`Atlas::epoch`);
else the raster looks it up again before the paint (`Work::looked_up`). A page that a picture reads is never changed: a new
mask goes into a copy of the page, and a page that is cleared gets new memory. So the memory is that of the atlases' pages,
and of the pages that the picture of this moment holds.

**A panic in a band** ends the picture when every thread is out of it. The log has the error, the frame is answered as not
painted, and its buffers go back. The next picture of the window is a whole one, painted by the raster thread alone, on the
CPU. If that one panics too, the raster thread ends with it.

**The order of the windows:** one picture is painted at a time, and the window that waits longest is next.

macOS paints with one thread (`glitnir::backing`).

### A scroll moves the picture

A view that scrolled by less than its height is not painted again. Its frame has a **move** (`glitnir::layer::Move`): the
view's band and a distance in rows. The raster copies the pixels of the band from their old place in the source to the new
place in the target, and then it paints the damage: the new rows and what does not go with the text.

- **Who makes it:** `mynd::layers`, the one store of what a window drew last. It keeps where each view's text stood. The
  same view in the same place with another scroll is a move; anything else (another size, scale, tab or line height, a
  repaint, two bands that overlap) is an ordinary frame. The key is the window and the view's block, so a scroll moves one
  pane of one window. The strip of the scroll bar is not in the band.
- **What is damaged:** `mynd::damage` compares each item with its old self moved by the distance. A row that moved costs
  nothing. An item that stayed (the card, its hairline, a notice over the text) costs only the parts in which it is not
  the same from row to row (`Prim::uneven`), at the old and at the new place. What an opaque surface covers at both places
  costs nothing. So a wrong move can cost time, but it cannot show a wrong picture.
- **Each frame has one answer.** The editor has one picture of a window on its way at a time. If a newer frame of a window
  comes while one waits, the one that waits is not painted: it is answered at once, its buffer is free again, and the
  editor draws the window whole.
- **The window's buffers:** the damage of the commit has each moved band whole, because the screen has the old picture there.
  An older buffer owes the same. The band itself is written whole for each picture, so a buffer never owes a part of a pane
  that moves now.
- **A glyph that is missing:** the atlas can clear a page between the layout of a text and its paint. The raster looks up
  the masks of such a text again, and one that is gone leaves a gap: the part of the picture stays damaged
  (`Work::missing`), a move takes that damage along, and the window's next picture paints it. A glyph with no mask, such as
  a space, is not missing (`glitnir::masks::Place::Blank`).
- **After a lost picture** (`App::uncommitted`) each layer sends its scene, also an empty one: the raster holds the scenes
  from before, and `mynd::layers` does not know them any more. A frame that the app could not build is the same, but the
  editor does not try it again by itself: the window's next change draws all of it.

`app/tests/moved.rs` compares each picture after a move with one that is painted whole, and counts the pixels that the raster
wrote.

### What a picture costs

Each compose counts its work (`glitnir::prim::Work`): the pixels composed, the colours worked out for shapes, the
primitives drawn, the pixels that they lay (a pixel under two of them counts twice), the masks asked of the atlases, the
bytes that the buffer owed, and the pixels that a scroll moved. It has the bands and the threads too, and what the bands
add: the primitives that a cut goes through (`again`). The other counts are the same for each number of threads, but for a
few colours of shapes. The raster answers it in `raster::Painted::work`. The tests hold these counts
(`crates/ui/glitnir/tests/shapes.rs`, `buffers.rs`, `bands.rs`), so a slower way to draw fails on any machine; the times are
measured by the timing rows of `app/tests/perf.rs` only.

**No hidden work.** A damaged part gets only the items that touch it, and nothing below the uppermost opaque item that covers
all of it: not the items, and not the background. A large part that is mostly below one opaque item is cut in two for it, so
round corners do not bring the background back under a whole pane (`glitnir::paint::rects`).

The CPU draws a shape by its parts (`crates/ui/glitnir/src/shape.rs`), and the pixels are those of a calculation of each
pixel, bit for bit:

- **Quad and gradient:** the inside is filled by rows. A coverage is worked out only in the four squares at the corners,
  as large as the radius. A gradient has one colour for each row or each column.
- **Ring:** only its four sides and its corners are visited, never the inside.
- **Shadow:** beside a straight side its strength depends on the distance to that side only, so there is one value for
  each column or row; at the corners each pixel has its own. When the next primitive is an opaque quad (a card's surface
  over its shadow), the shadow is not drawn below the quad's inside. So keep a card's shadow directly before its surface.
- **A primitive whose bounds do not touch the damaged rectangle** is skipped, and its glyphs are not looked up.
- A shape longer than 16384 px, with a radius over 1024 px or further than 2^20 px from the origin is calculated for each
  pixel, because a float's step is not small there.

Damages that overlap are cut first (`glitnir::geom::disjoint`), so each pixel is painted once: a translucent shape that is
laid twice has a wrong colour.

The raster keeps the last scenes of the open windows only: with each turn the run loop says which these are
(`Raster::windows`). A hidden window is not painted and gets no buffer; its idle buffers go, all but the newest.

## Seeing the decisions

`render.flash-damage` tints each damaged rectangle by its unit: CPU `mot::Token::Info`, compositor `Token::Ok`, GPU
`Token::Attention` (`plan::flash::prims`, ids from `FLASH_IDS`).

## Motion on the presented clock

`glitnir::motion::Layers` holds a window's floating layers' show and hide legs. A layer's state at a presented time is
a function of that time and the commits, never of how many frames were drawn, so two windows at different rates agree.
A hidden layer stays until its hide leg ends; `Layers::reap` then drops it and its OS layer may go.
`motion::CrossFade` turns a layout change into a transition: an item in both layouts moves, a new one fades in, a gone
one fades out at its old place. With `ui.motion = reduced` it lands at once.
