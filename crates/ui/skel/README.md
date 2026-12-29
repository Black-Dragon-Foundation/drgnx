# skel

The editor's native shell layer: a Rust library, built as an rlib, with no C entry point (and it re-exports nothing of
Glitnir). The Wayland backend (`src/wayland/` and its dependencies) sits behind the default feature `wayland`. New
shell calls go into `trait ShellBackend`. The macOS backend (`src/macos/`) still answers its platform calls in
printed-list texts (`macos/lisp.rs`) until it is ported to typed calls.

- Dependencies are locked (`Cargo.lock`, with each crate's SHA-256) and the build runs `--locked`: cargo fetches them
  from crates.io. Third-party crates are limited to wayland-client, wayland-backend,
  wayland-protocols, xkbcommon, rustix and their dependencies, plus the image decoders Glitnir depends on (png, gif,
  image-webp and theirs, the same versions as `../glitnir/Cargo.lock`), the macOS backend's objc2 crates, and resvg
  (feature `svg`, on with `macos`; with text and the system's fonts, no raster images) and its dependencies.
  The runner checks build and test `svg` on Linux too: it is pure Rust.
- The crate takes the workspace's checks (`ratatoskr jobs check WORKTREE tag=T fmt clippy build nextest`) and the workspace's
  `deny.toml`.

## The shell API

`src/api.rs` (the `ShellBackend` trait), `src/caps.rs` (`NhShellCaps`), `src/event.rs` (`ShellEvent`, the records) and
`src/lib.rs` (`open`, which gives the glue a `Box<dyn ShellBackend>`) name no windowing backend. The test
`api::no_wayland_names_in_ffi` keeps `wayland_` out of everything but
`src/wayland/`. `caps::profile_names_map`
checks that each global of the recorder's `mutter` profile has a field in `NhShellCaps` (`caps::GLOBAL_FIELDS` is the
name table; `wl_shm` and `wl_output` have no field).

A request that has no counterpart on a backend (`move`, `resize`, `show_menu`, `set_app_id`, `ack_configure`) is
accepted and does nothing; so is a capability the backend does not have (its field is 0). That is the same rule as for
a missing Wayland protocol, so it is "fits", not "needs change".

### API check (macOS and X11)

macOS with AppKit (CoreAnimation composites, so the CPU compose step is not used, and child frames are separate child `NSWindow`s, which are outside this API so far). X11 with x11rb, with no fractional
scale: `scale120` = 120 x (Xft DPI / 96), and server-side decorations always (`ssd` true).

| Call | macOS (AppKit, Core Animation) | X11 (x11rb) | Verdict |
|---|---|---|---|
| `open`, `close` | `NSApplication` set-up; the display name is ignored | `connect(DISPLAY)` | fits |
| `wake_fd` | a pipe the main-thread event hook writes when it queues an event | the connection's fd | fits |
| after `DISCONNECTED`: every other call returns `DISCONNECTED`, a waiting read gives up, `close` frees everything; `last_error` (a protocol error's text, empty for a hangup) | the window server does not go while the app runs: never `DISCONNECTED`, `last_error` empty | the I/O error handler (`XSetIOErrorExitHandler`) posts `DISCONNECTED` instead of exiting; `last_error` is the `XGetErrorText` of a fatal X error, empty for an I/O error | fits |
| `set_reconnect`, `reconnect`, `connection_state`; events `RECONNECTING`, `RECONNECTED`; error `RECONNECTING` (−9): with it on, a hangup posts what the loss ends (held buttons released, a preedit cleared, a drag over us left, our drag done, outputs left) and `RECONNECTING`; calls that send return `Reconnecting`; bounded `reconnect` steps connect to the same socket again, rebind the globals, the input and the buffers (same memfds), make the windows again and post `RECONNECTED`.  Popups close first (`POPUP_DONE`, topmost first, the record dropped); top-levels come back with their title, app id, min size, maximized or fullscreen state, decoration request, session name (reopened as `recover`) and idle inhibitor; a window's OS layers come back when the host takes `RECONNECTED` (`shell::Native`: new subsurfaces under the new surface, the same buffers' memfds, their position, opacity, crop and shown buffer, all with the window's next commit); window ids stay; nothing commits before the new configure, which is a content ack; owned selections are offered again at the first serial, other clients' offers go (an empty `SELECTION`); export handles and tokens are made afresh | the window server does not go while the app runs: `set_reconnect` is `Unsupported`, the state stays up | the X server going ends the session: `set_reconnect` is `Unsupported` (X has no restart in place) | fits |
| `caps` | fixed record: no optional protocols (fields 0), `ssd` true | fixed record: `ssd` true, no Wayland-only fields | fits |
| `next_event`, `dispatch_main` | `NSEvent`s from `sendEvent:` become records; dispatch pumps the run loop once | `poll_for_event` and the XInput2 and RandR events become records; dispatch is a no-op | fits |
| `window_new` | `NSWindow initWithContentRect:`, style mask from the flags | `CreateWindow` plus `WM_PROTOCOLS`, `_NET_WM_STATE` | fits |
| `window_destroy` | `close` | `DestroyWindow` | fits |
| `set_title` | `setTitle:` | `_NET_WM_NAME` | fits |
| `set_app_id` | none per window (the bundle id is per app): no-op | `WM_CLASS` | fits |
| `set_min_size` | `contentMinSize` | `WM_NORMAL_HINTS` min size | fits |
| `set_fullscreen` | `toggleFullScreen:` | `_NET_WM_STATE_FULLSCREEN` | fits |
| `set_maximized` | `zoom:` | `_NET_WM_STATE_MAXIMIZED_*` | fits |
| `minimize` | `miniaturize:` | `WM_CHANGE_STATE` iconic | fits |
| `move` | `performWindowDragWithEvent:` with the last mouse event | `_NET_WM_MOVERESIZE` | fits |
| `resize` | no client-started edge resize: `Unsupported`. The edges are our own (`macos/resize.rs`, `resize.rs`): the window class's `sendEvent:` takes a left press in the band (a few points outside the frame, a few inside, the corners) before AppKit, so its live-resize loop never starts; each drag step (Option about the centre, Shift keeping the aspect ratio) is a configure, and the window takes the frame once the host has committed a surface of that size, the steps in between coalescing to the newest. `(nhmac-stats)`'s `:stretched-frames` counts commits whose surface is not the content's size | `_NET_WM_MOVERESIZE` with the edge | fits |
| `show_menu` | no window menu: no-op | `_GTK_SHOW_WINDOW_MENU`, or no-op | fits |
| `ack_configure` (serial, flags: `ACK_CONTENT` for an ack that changes what the window shows; sent with the tree's next commit) | no configure handshake: no-op (`CONFIGURE` events come from `windowDidResize:`) | answers `_NET_WM_SYNC_REQUEST` with that serial, or no-op | fits |
| `set_cursor`: the shape over the window that has the pointer; a shape that is shown already sends nothing, a new enter does. At each enter the reader thread sends the default shape itself, so the desktop never keeps the shape of the window before (Wayland, with `wp_cursor_shape`) | `NSCursor` set (`macos/cursor.rs`): not in the band of the window's edges, which has its own cursors, and not while a button is down; `HIDDEN` is `Unsupported` | cursor font via `ChangeWindowAttributes` | fits |
| `set_timer` (one deadline on `CLOCK_MONOTONIC`, a `Timer` event when due; Wayland: a thread of its own that posts it and signals the wake fd) | not yet: `Unsupported` (the glue's minimap pointer is Linux only until Naglfar) | not yet: `Unsupported` | needs change |
| `window_activate` | `activateIgnoringOtherApps:` (the token is ignored) | `_NET_ACTIVE_WINDOW` (the token is the startup id) | fits |
| `window_scale` | `backingScaleFactor` x 120 (120 or 240) | 120 x Xft DPI ratio | fits |
| `window_ssd` | always true (the system draws the title bar) | true | fits |
| `window_new` kind popup, `set_position` (a popup's anchor); kind child and `stack` are `Unsupported` (no host makes child windows; a window's subsurfaces are its OS layers) | a child `NSWindow` (`addChildWindow:ordered:`, `setFrameOrigin:`); a popup is a borderless child panel placed by the host from the anchor | an override-redirect window (`XMoveWindow`, `XConfigureWindow` stack mode); `POPUP_DONE` never sent | fits |
| popup flag `WIN_GRAB`, `window_grabbed`, popup destroy order (descendants and grabbing popups above, topmost first) | a menu panel run modally (`NSMenu`-style tracking: the app takes every event until it closes); destroy order is free | `XGrabPointer` and `XGrabKeyboard` on the override-redirect window (a failed grab is "not grabbed"); destroy order is free | fits |
| `set_size` (popups) | `setFrame:display:` on the panel, placed again from the anchor; never "redraw all" | `XMoveResizeWindow`, placed again from the anchor; never "redraw all" | fits |
| events: `TOUCH` (39; down, motion, up, cancel per point, posted per touch frame), `PINCH` (40; begin, update, end; cumulative scale) | no touch screens (`TOUCH` never sent); `magnifyWithEvent:` (`magnification` summed into the scale) | XInput2 2.2 `XI_TouchBegin`/`Update`/`End` (no frames: one record each); XInput2 2.4 `XI_GesturePinchBegin`/`Update`/`End` | fits |
| `set_input_region`, `set_mapped` | `ignoresMouseEvents` for an empty region (a hit-test override otherwise); `orderOut:` / `orderFront:` | `XShapeCombineRectangles` (input); `XUnmapWindow` / `XMapWindow` | fits |
| `present_begin`, `present_open`, `present_commit`, `present_drop`, `present_bare`, `window_dirty`, `window_ready` (inline presenting: leases on a buffer from the window's pool and on the picture before it (`glitnir::pool`), its damage, a bare commit; the pacer says when the next frame may go. The leases may go to a paint thread; the calls stay on the host's) | the window's `CALayer.contents`, paced by the display link | MIT-SHM puts with the Present extension (`PresentPixmap`, `PresentCompleteNotify` paces) | fits |
| OS layers (`shell::Native`: each `glitnir::layer` a window commits is a sync subsurface of the window, committed before the root; scrolling tiles move by `wp_viewport` crops) | a `CALayer` per layer in one `CATransaction` (not yet: macOS waits for its rebuild on `glitnir::layer`) | none: the layers are drawn into the window's buffer | fits |
| commit-time state: `set_position`, `stack`, `set_input_region`, `set_mapped` (off), `set_alpha`, `set_geometry` and the re-arm are recorded and sent with the window's next commit | the recorded layer properties are set inside the window's `CATransaction`; `NSWindow` calls stay on the main thread | the recorded requests go out right before the window's `PresentPixmap` | fits |
| events: `KEY`, `MODIFIERS`, `BUTTON`, `POINTER_*`, `SCROLL` | `keyDown:` (`keyCode`, `characters`), `flagsChanged:`, mouse and `scrollWheel:` (`v120` 0, the precise deltas in `dx`, `dy`) | XInput2 key and button events through xkb (`v120` from wheel buttons) | fits |
| events: `CONFIGURE`, `CLOSE`, `SCALE`, `FOCUS`; a floating top-level's `CONFIGURE` that the compositor sent before it read a size the window chose itself (the commit carrying that window geometry asks for a frame callback on the main queue: a configure before its `done`, or while the size waits for its commit, that asks for a size the window had, until a configure asks for the new size; not a `wl_display.sync`, which mutter answers before a configure it sends at its repaint) comes with 0 x 0, the window's choice: the last size asked wins | `windowDidResize:`, `windowShouldClose:`, `windowDidChangeBackingProperties:`, `windowDidBecomeKey:` (which, with the Dock's return and either end of a full-screen transition, gives the host view back its first responder when AppKit left the window holding it, so keys reach the text input system) | `ConfigureNotify`, `WM_DELETE_WINDOW`, an Xft DPI change, `FocusIn` | fits |
| events: `FRAME_DONE` | the display link (`presented_ns` 0 unless known) | after `XShmPutImage` completes (`presented_ns` 0) | fits |
| events: `FRAME_READY` (21, inline mode: the window's pacer lets it present) | the display link: ready when the layer may show the next bitmap (always, once drawn); child windows show in the root's walk | idle after `XShmCompletion` of the last put; children's puts in the root's walk | fits |
| events: `OUTPUT_ADD`, `OUTPUT_CHANGE`, `OUTPUT_REMOVE`, `ENTER_OUTPUT`, `LEAVE_OUTPUT` | `NSScreen`, `didChangeScreenParameters`, `windowDidChangeScreen:` | RandR monitors (a window's monitor from its position) | fits |
| event: `Moved` (a top-level's top-left, logical pixels from the main screen's top-left) | `windowDidMove:`, and after each new scale and at creation | none (Wayland clients have no position) | macOS only |
| events: `DISCONNECTED` | never sent | connection error | fits |
| `set_decorated` | `styleMask` with or without the title bar | `_MOTIF_WM_HINTS` decorations | fits |
| `bell` | `NSBeep` | `XkbBell` | fits |
| `inhibit_idle` | an `IOPMAssertion` (`PreventUserIdleDisplaySleep`) | the XScreenSaver `Suspend`/DPMS request | fits |
| `window_export` | none (sandbox handles do not exist) | the window's XID as text | fits |
| `activation_token` | none: an empty token | a `_NET_STARTUP_ID` for the window | fits |
| `session_open`, `window_session_remove` | state restoration (`NSWindowRestoration`) | `XSMP` session management | fits |
| `window_stacking` (empty: no child windows), `draw_count` (records for tests: a window's commits that showed something) | the child windows' order, and the tree's `CATransaction`s | the children's stacking order, and the tree's `PresentPixmap`s | fits |
| `tree_snapshot` (tests and captures: a root's tree as the compositor was given it) | the tree's layers rendered into one image | the tree's windows composed from their pixmaps | fits |
| `set_alpha` | `alphaValue` | `_NET_WM_WINDOW_OPACITY` | fits |
| `selection_own`, `selection_disown`, `selection_owned` | `NSPasteboard` `declareTypes:owner:` with the copied bytes per type; no system primary selection, so `PRIMARY` stays inside the process | `SetSelectionOwner` on `CLIPBOARD` or `PRIMARY`, answering `SelectionRequest` from the copy (INCR for large data) | fits |
| `selection_types`, `selection_read` | the pasteboard's `types` and `dataForType:` (synchronous, the timeout never runs out) | `ConvertSelection` to `TARGETS` or the type, waiting for `SelectionNotify` up to the timeout | fits |
| `selection_ask` (a read with no wait: the bytes when they are there, else a read for a thread of the host, which ends when the offer goes or the host drops its stop) | `dataForType:`, always at once | `ConvertSelection`, with the wait on the host's thread | fits |
| events: `SELECTION` | the pasteboard's `changeCount`, checked when the app becomes active | `XFixesSelectionNotify` | fits |
| drop target (Rust only): `selection_types`, `selection_read` with `SEL_DND` (our own drag's bytes without a round trip), `dnd_status`, `dnd_finish`; events `DND_ENTER`, `DND_MOTION`, `DND_LEAVE`, `DND_DROP` (32–35) | `NSDraggingDestination`: `draggingEntered:`, `draggingUpdated:` (its return value is the status), `draggingExited:`, `performDragOperation:` reading the dragging pasteboard | XDND target: `XdndEnter`, `XdndPosition` answered by `XdndStatus`, `XdndLeave`, `XdndDrop`; `ConvertSelection` of `XdndSelection`; `XdndFinished` | fits |
| drag source (Rust only): `drag_start` (with the press still held), `drag_cancel`; events `DRAG_ACTION`, `DRAG_DROPPED`, `DRAG_DONE` (36–38; `DRAG_DONE` comes before `DISCONNECTED`) | `beginDraggingSessionWithItems:event:source:` with the held mouse-down event; `draggingSession:endedAtPoint:operation:` is `DRAG_DROPPED` and `DRAG_DONE` together (operation none: cancelled) | XDND source: own `XdndSelection` and grab the pointer from the held press; `XdndStatus` gives the action, `XdndDrop` sent is dropped, `XdndFinished` is done | fits |
| `abandon` (the connection's socket and every thread's stop and done report, for a host that drops a backend whose state is in doubt: shut down, bounded join, leak) | a pipe the host can close, and the display-link thread's stop | the connection's fd, and the event thread's stop | fits |
| `text_input_enable`, `text_input_cursor`, `text_input_surrounding` (an `ime::Surrounding`: the text, the cursor and the anchor in characters of it), `take_text`; events `PREEDIT`, `COMMIT_TEXT`, `DELETE_SURROUNDING` | `NSTextInputClient` on the root view, answered from the pushed state (`macos/ime.rs`, `ime.rs`: ranges in characters of the pushed text); text-making and dead keys go through `interpretKeyEvents:`; no delete record (macOS replaces ranges in `insertText:`). The same pushed state makes the root view an accessibility text area (`macos/ax.rs`: its value the line, its selected text the region, its frame the cursor) and moves Zoom to the cursor when Zoom is on and the cursor moved (`(nhmac-stats)`'s `:zoom-calls`) | XIM or ibus over D-Bus (preedit callbacks, `XIM_SET_IC_VALUES` for the spot) | fits |
| `app_call`, `app_query` (a request by kind, its arguments and answer as Lisp text; Naglfar's `nhmac--call` and `nhmac--query`) | the AppKit backend (`src/macos/app.rs`, behind the feature `macos`): the requests no other call carries; a query may run a modal session. Kinds served: `set-resource`, `unset-resource`, `get-resource`, `stats`, `menu-bar` (the native menu bar from a tree of records, `menu.rs`/`macos/menus.rs`), `menu-dock`, and `menu-popup` (a popup menu's tracking loop, the chosen place as the answer); a bar choice comes back as the `Menu` event. The `ns-*` functions NS defines in C go through `macos/nsapp.rs`: `badge`, `dock-progress`, `attention`, `hide`, `hide-others`, the panels (`about-panel`, `color-panel`, `character-palette`), `warp-mouse` and `mouse-position`, `z-order` and `restack`, `send-items` (the sharing picker), `sleep-block` and `sleep-unblock` (a power activity), `applescript`, `ax-trusted` | not used: `Unsupported` (the trait's default, as on Wayland) | fits |

Result: every row fits; the API needed no change beyond the two platform calls.

## Frame parameters

Every frame parameter of the host's table either has its effect on a frame of the shell or is accepted, stored and
listed here as a no-op with its reason (`frame-parameter` returns what was set either way).

| Parameter | On the shell |
|---|---|
| `alpha` | `wp_alpha_modifier_v1` on the window's surface: the multiplier is surface state, so the window owes a commit and a bare one carries it. Without the protocol the glue multiplies the composed pixels. The active value while the frame is the highlighted one, the inactive one otherwise, never below `frame-alpha-lower-limit` (as pgtk) |
| `alpha-background` | the backing is drawn with it |
| `undecorated` | at creation the window asks for no decorations (client-side mode, and our title bar is not drawn); changed later, the window asks the compositor again and our title bar comes or goes at once. On every compositor the window keeps invisible resize margins, so it can still be resized from its outer edge (`nhwl-toplevel-chrome-p`): one that offers server-side decorations (KWin) draws none around a window that asked for none. Only a compositor that decorates it anyway (its answer is server-side) draws the border itself. A maximized, fullscreen or tiled window keeps the compositor's size; a floating one keeps its native size (as X11) |
| `toplevel-chrome` (Nidhogg's own, Glitnir) | an undecorated top-level's corners and shadow, an alist of `corner-radius` and `shadow` as in `child-frame-chrome`: drawn in its margins while it floats where `nhwl-toplevel-chrome-p` holds (transparent outside the radius); none maximized, fullscreen or tiled. The input region stays the window and its resize band |
| `inhibit-idle` | non-nil holds an idle inhibitor (`zwp_idle_inhibit_manager_v1`) on the frame's surface, nil releases it; a compositor without the protocol ignores it |
| `fullscreen` | `fullboth` and `maximized` as asked; `fullwidth` and `fullheight` maximize (a client cannot fill one direction) |
| `width`, `height`, `min-width`, `min-height` | the size; the compositor is told the smallest size (one column and one line, the bars and our title bar: `xdg_toplevel.set_min_size`), as GTK's size hints |
| `border-width`, `internal-border-width`, `child-frame-border-width`, `right-divider-width`, `bottom-divider-width`, `left-fringe`, `right-fringe`, `line-spacing`, `tab-bar-lines`, `menu-bar-lines`, `tool-bar-lines` | the host's own layout, redrawn |
| `font`, `font-backend`, colours (`foreground-color`, `background-color`, `cursor-color`, `border-color`), `cursor-type`, `screen-gamma`, `no-special-glyphs`, `borders-respect-alpha-background` | the host's drawing |
| `name`, `title` | the window's title (`xdg_toplevel.set_title`) and our title bar |
| `visibility` | shown or hidden; `icon` minimizes |
| `parent-frame`, `z-group` (child frames), `no-accept-focus` | none on Wayland: child windows are `Unsupported` |
| `nhwl-popup` (Nidhogg's own, with `parent-frame`, at creation) | the frame is a popup frame, the window of a menu level: an `xdg_popup` of the parent's window, made when the frame is shown and destroyed when it is hidden (its popup frames first). The value is `(X Y W H . PLIST)`, the rectangle it sits beside in device pixels of the parent's native area; PLIST has `:gravity` (`bottom-right` by default, or `top`, `bottom`, `left`, `right`, `top-left`, `bottom-left`, `top-right`), `:adjust` (a list of `flip-x`, `flip-y`, `slide-x`, `slide-y`; all by default) and `:grab` (it takes the keyboard and pointer, so a click elsewhere dismisses it). A new X or Y moves the shown popup; the other fields apply when it is shown next. A resize gives the popup the new size. Keys and pointer events on it go to its frame; the keyboard moving between a top-level and its own popups is no focus change for the host. The compositor dismissing it is a `delete-frame` event for the frame |
| `auto-raise`, `auto-lower`, `unsplittable` | generic |
| `mouse-color` | no-op: a compositor's cursor (`wp_cursor_shape_v1`) has no colour |
| `icon-name` | no-op: Wayland has no icon title |
| `icon-type` | no-op: the icon comes from the desktop file |
| `left`, `top` on a top-level | no-op: Wayland gives a top-level no position |
| `z-group` on a top-level, `sticky`, `skip-taskbar`, `shaded` | no-op: no protocol for them |
| `no-focus-on-map` | no-op: the compositor decides whether a new window takes the focus |
| `override-redirect` | no-op: Wayland has no override-redirect windows |
| `inhibit-double-buffering` | no-op: the backing is single, and the shell's buffers are its own |
| `wait-for-wm` | no-op: the first configure is always awaited |
| `tool-bar-position` | no-op: the tool bar is drawn by the host, on top |
| `scroll-bar-width`, `scroll-bar-height`, `vertical-scroll-bars`, `horizontal-scroll-bars`, `scroll-bar-foreground`, `scroll-bar-background` | no-op: the shell has no toolkit scroll bars |
