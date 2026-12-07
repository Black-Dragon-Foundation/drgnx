//! The presenter: `present_begin` hands out a buffer of the window's pool, `present_commit` shows it.
//!
//! A commit attaches the buffer, damages it (buffer coordinates), sets the viewport destination to the logical size the
//! buffer maps onto exactly (cutting the buffer's last device row or column with the viewport's source when no logical
//! size does, `scale::viewport_size`) and `buffer_scale` 1 (the integer scale without a viewporter), requests a frame
//! callback (and presentation feedback for the statistics) and commits.
//!
//! One pacer per tree decides when the host may draw: a tree is a root (a top-level window or a popup) and its child
//! windows, which are sync subsurfaces committed before their parents, the root last.  Children have buffers but no
//! pacer: their drawing, their owed state and their buffer releases wake the root.  The host calls `window_dirty` and
//! draws when it gets `FRAME_READY` (or `window_ready` says so).  The pacer is `Idle` or `Waiting` for the frame
//! callback of the last commit that carried content; a commit without new content (an ack, empty damage) requests no
//! callback and leaves the state alone.  An ack never waits: it makes the pacer ready at once, in any state but
//! starved.  A pacer is starved when `present_begin` found every buffer busy and leaves that state on a release; when
//! it is idle and the two buffers are busy, the pool grows to three first.  A suspended window only acks.  A pacer that
//! waits re-arms (a callback and an empty commit) when a configure, the end of suspension, `wl_surface.enter` or a
//! scale change shows the surface may be visible again.  Presentation feedback never gates anything.  Callbacks,
//! feedback and releases run on the reader queue.  The buffer policy is `glitnir::pool`.
//!
//! **The window owns its commit-time state.**  Once a window's role is set up (`present_register`), every request
//! whose effect waits for `wl_surface.commit` is recorded on its `Present` (position, stacking, input region, unmap,
//! alpha, window geometry, the re-arm) and sent right before the commit it belongs to, through the proxies in its
//! `Commit` record.  The window's layers other than its root (`oslayer.rs`) are subsurfaces of its surface, committed
//! before it.

use crate::api::*;
use crate::event::*;
use crate::wayland::conn::Shared;
use crate::wayland::reader::ReaderState;
use crate::wayland::scale::{SCALE_ONE, buffer_size, viewport_size};
use crate::wayland::shm::ShmBuf;
use crate::wayland::wire::Wire;
use crate::wayland::{MainState, WaylandShell};
use glitnir::geom::Rect;
use glitnir::pool::{BufferSlot, GROWN_BUFFERS, Pool, merged};
use kvardi::Px;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use stund::Instant;
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1;
use wayland_protocols::wp::presentation_time::client::wp_presentation::{self, WpPresentation};
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{
    self, WpPresentationFeedback,
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;

/// The proxies a window's commits go through.
pub(crate) struct Commit {
    pub(crate) surface: WlSurface,
    /// A top-level's or popup's (acks, window geometry); a popup made again gets a new one.
    pub(crate) xdg: Option<XdgSurface>,
    /// A child's (its position, and its stacking in its parent's record).
    pub(crate) subsurface: Option<WlSubsurface>,
    pub(crate) viewport: Option<WpViewport>,
    /// Made at the window's first `set_alpha`.
    pub(crate) alpha: Option<WpAlphaModifierSurfaceV1>,
    /// The surface's scale now, times 120 (the viewport destination and the buffer scale follow it).
    pub(crate) scale120: u32,
    /// The viewport's source cuts the buffer (`scale::viewport_size`).
    pub(crate) cut: std::sync::atomic::AtomicBool,
}

/// Double-buffered state the host asked for, waiting for the commit that carries it.
#[derive(Default)]
pub(crate) struct Recorded {
    /// A child's offset in its parent.  It applies with the parent's commit (Smithay's: the child's own, so a move
    /// makes the child owe one too); it goes right before the child's.
    pub(crate) position: Option<(i32, i32)>,
    /// This surface's children's stacking, in the order asked (child, sibling, above): it applies with this surface's
    /// commit.
    pub(crate) stack: Vec<(WlSubsurface, WlSurface, bool)>,
    /// The input region (logical pixels); empty: the whole surface.
    pub(crate) input: Option<Vec<Rect>>,
    /// Show nothing: the commit attaches no buffer (a commit with one maps the surface again instead).
    pub(crate) unmap: bool,
    pub(crate) alpha: Option<u32>,
    /// A top-level's window geometry: it goes only with a buffer.
    pub(crate) geometry: Option<Rect>,
    /// A waiting pacer asks again: a frame callback and an empty commit, unless the tree's commit is paced anyway.
    pub(crate) rearm: bool,
}

/// The newest of the recorded state that went out: what a surface made again after a reconnect sends again.
#[derive(Default)]
pub(crate) struct Sent {
    input: Option<Vec<Rect>>,
    alpha: Option<u32>,
    geometry: Option<Rect>,
}

/// A window's presenter state, shared with the reader thread's handlers.
pub struct Present {
    window: u64,
    pool: Pool,
    bufs: HashMap<usize, ShmBuf>,
    /// The slot `present_begin` handed out and nothing committed yet.
    begun: Option<BufferSlot>,
    /// The pacer waits for the frame callback of its last commit with content.
    waiting: bool,
    /// The frame callback of a root's newest commit that asked for one, until it is done.  An older callback's done
    /// says nothing of the newer commits.
    newest_frame: Option<WlCallback>,
    /// A `present_begin` found every buffer busy: the next release makes the pacer ready again.
    starved: bool,
    /// The host drew something since its last frame.
    dirty: bool,
    /// The newest configure serial the host acked, recorded until the commit that carries it.
    ack: Option<u32>,
    /// The recorded ack changes what the window shows (a new size, first configure, a CSD state change): only a
    /// buffer carries it.  Sticky until a buffer does.
    ack_content: bool,
    /// Surface state (a child's position or stacking) that waits for a commit.
    owed: bool,
    /// A child's tree root: the root paces the tree, so a child posts nothing itself (`None` for a root).
    root: Option<Arc<Mutex<Present>>>,
    /// A root: a child committed a buffer since the root's last commit, so the root's next commit is paced (frame
    /// callback and feedback) even without a buffer of its own.
    tree_content: bool,
    /// The root's first configure came (children are configured at creation).
    configured: bool,
    /// A root committed a buffer since its role was made: the compositor has it mapped.
    mapped: bool,
    /// The size of a root's newest committed buffer.
    shown: (i32, i32),
    /// A popup shows nothing while its place was worked out against a parent that is not the one the compositor will
    /// judge it against: unmapped, or of another size (see `popup.rs`).
    awaits_parent: bool,
    /// Bumped by each parent's commit that makes the place stale: only a reposition sent after it ends the wait.
    place_gen: u64,
    /// The popups that hang on this root.
    popups: Vec<Arc<Mutex<Present>>>,
    /// `FRAME_READY` was posted and the host has not asked `window_ready` since.
    notified: bool,
    /// The compositor says the window is not shown (xdg_toplevel `suspended`).
    suspended: bool,
    shared: Option<Arc<Shared>>,
    /// Presentation feedback so far (statistics only).
    presented: u32,
    discarded: u32,
    /// Buffers freed by trimming or a resize.
    freed: usize,
    /// A top-level's configure came and the host has not answered it yet.
    unanswered: bool,
    pub(crate) commit: Commit,
    pub(crate) rec: Recorded,
    sent: Sent,
    /// The window was made again after a reconnect: its next configure is a content ack, whatever the host's flag.
    content_next: bool,
    /// The window was destroyed: nothing commits it any more.
    retired: bool,
    /// The refresh period presentation feedback reported (0: none yet).
    refresh_ns: u32,
    /// A top-level: the size its newest configure asked for, logical ((0, 0): the window's own choice); none before
    /// its first configure on the connection.
    suggested: Option<(i32, i32)>,
    /// A top-level: the window-geometry sizes the compositor had of it before sizes it chose itself, kept until the
    /// newest such commit has been shown (its frame callback on the main queue, `echo_gen`) or a configure asks for
    /// that commit's size.  A configure of one of them was made before the compositor read that commit
    /// (`MainState::present_stale`).
    echoes: Vec<(i32, i32)>,
    echo_gen: u64,
}

/// The user data of the main-queue frame callback of a top-level's commit of a size of its own: its presenter state
/// and the callback's number.  A sync would not do: mutter answers one as soon as it reads it, and sends a configure
/// it made before it read the commit at its next repaint, after that answer.  A frame callback's `done` comes once
/// the compositor has shown the commit, after the configures of that repaint (it sends them first), and on the main
/// queue it is dispatched after them.
pub(crate) struct EchoFrame(Arc<Mutex<Present>>, u64);

/// The states in which the compositor, not the window, sets a top-level's size.
const COMPOSITOR_SIZED: u32 = NHSHELL_STATE_MAXIMIZED
    | NHSHELL_STATE_FULLSCREEN
    | NHSHELL_STATE_RESIZING
    | NHSHELL_STATE_TILED_L
    | NHSHELL_STATE_TILED_R
    | NHSHELL_STATE_TILED_T
    | NHSHELL_STATE_TILED_B;

/// The user data of a `wl_buffer`: its window's presenter and its slot.
pub type BufData = (Arc<Mutex<Present>>, usize);

/// Lock a presenter state (a poisoned lock is taken as it is).
pub(crate) fn lock(p: &Mutex<Present>) -> MutexGuard<'_, Present> {
    saman::lock(p)
}

fn now_ns() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

impl Present {
    fn new(
        window: u64,
        commit: Commit,
        shared: Option<Arc<Shared>>,
        root: Option<Arc<Mutex<Present>>>,
    ) -> Present {
        Present {
            commit,
            rec: Recorded::default(),
            sent: Sent::default(),
            content_next: false,
            retired: false,
            window,
            pool: Pool::new(),
            bufs: HashMap::new(),
            begun: None,
            waiting: false,
            newest_frame: None,
            starved: false,
            dirty: false,
            ack: None,
            ack_content: false,
            owed: false,
            // a child needs no configure
            configured: root.is_some(),
            mapped: false,
            shown: (0, 0),
            awaits_parent: false,
            place_gen: 0,
            popups: Vec::new(),
            root,
            tree_content: false,
            suspended: false,
            notified: false,
            shared,
            presented: 0,
            discarded: 0,
            freed: 0,
            unanswered: false,
            refresh_ns: 0,
            suggested: None,
            echoes: Vec::new(),
            echo_gen: 0,
        }
    }

    /// What the host may do now: `CONTENT` (draw and present a buffer: drawn content when idle and shown, or a content
    /// ack, which never waits), with `ACK` when a content ack is what waits, and `OWED` (a commit is owed: a bare ack
    /// or surface state, starved or not).
    fn ready(&self) -> u32 {
        let open = self.configured && !self.starved && !self.awaits_parent;
        let content_ack = open && self.ack_content;
        let content = content_ack || (open && self.dirty && !self.waiting && !self.suspended);
        // a re-arm waits for a content ack's commit, which asks for a callback itself (when a buffer is free)
        let rearm = self.rec.rearm && !(open && self.ack.is_some() && self.ack_content);
        let owed =
            self.configured && (self.owed || rearm || (self.ack.is_some() && !self.ack_content));
        u32::from(content) * NHSHELL_READY_CONTENT
            + u32::from(content_ack) * NHSHELL_READY_ACK
            + u32::from(owed) * NHSHELL_READY_OWED
    }

    /// The pacer is ready: post `FRAME_READY` once until the host asks `window_ready` (or takes the record).
    fn notify(&mut self) {
        if self.ready() == 0 || self.root.is_some() {
            return;
        }
        if let (false, Some(shared)) = (self.notified, &self.shared) {
            self.notified = true;
            shared.post(Record::new(ShellEvent::FrameReady, self.window, 0));
            shared.wake.signal();
        }
    }

    /// Feedback for the coming commit (statistics, and `FRAME_DONE`).
    fn ask_feedback(&mut self, wire: &Wire, me: &Arc<Mutex<Present>>) {
        if let Some(pres) = &wire.presentation {
            pres.feedback(&self.commit.surface, &wire.rqh, me.clone());
        }
    }

    /// Drop the buffers the pool let go of.
    fn reap(&mut self, now: u64) {
        for s in self.pool.trim(now) {
            if self.bufs.remove(&s.id).is_some() {
                self.freed += 1;
            }
        }
    }

    /// Destroy every buffer (the buffers hold this state through their user data).
    pub fn clear(&mut self) {
        self.bufs.clear();
        self.begun = None;
        self.popups.clear();
    }

    /// A root's buffer of `size` went.  The compositor placed the popups on it against the root as it was before this
    /// commit: on the first buffer or a new size they wait, and the host's thread places them again.  The tree's mutex
    /// is held; a popup's follows it, as a child's does.
    fn parent_shown(&mut self, size: (i32, i32)) {
        if self.root.is_some() || (self.mapped && self.shown == size) {
            return;
        }
        self.mapped = true;
        self.shown = size;
        let Some(shared) = &self.shared else {
            return;
        };
        let mut again = Vec::new();
        for popup in &self.popups {
            let mut p = lock(popup);
            if !p.retired {
                p.awaits_parent = true;
                p.place_gen += 1;
                again.push(p.window);
            }
        }
        shared.place_popups(again);
    }

    /// The connection was made again (`me` is this state's own handle): each buffer gets a new `wl_buffer` from its
    /// own memfd, so what it holds stays, and every slot counts as released, as the old compositor will never say.
    pub(crate) fn reconnected(&mut self, me: &Arc<Mutex<Present>>, wire: &Wire) {
        // a buffer handed out and never committed goes back unused
        if let Some(s) = self.begun.take() {
            self.pool.abandon(s);
        }
        let Some(shm) = &wire.shm else {
            self.clear();
            return;
        };
        for (&id, buf) in &mut self.bufs {
            buf.remake(shm, &wire.mqh, &wire.rqh, (me.clone(), id));
            self.pool.released(BufferSlot {
                id,
                age: 0,
                w: buf.w,
                h: buf.h,
            });
        }
        self.starved = false;
    }

    /// The shell closes: the buffers go (unmapped), and so do the links that a reference cycle through a buffer's or
    /// callback's user data would keep alive (the shared state's descriptors, the root presenter).
    pub(crate) fn release(&mut self) {
        self.clear();
        self.shared = None;
        self.root = None;
    }

    /// A slot of `w` x `h` for the next frame: a free buffer of the pool, or a new one when the pacer is idle (or
    /// carries a content ack) and every buffer is busy.  `None`: starved (the release that ends it brings the draw
    /// back).
    fn take_slot(&mut self, w: i32, h: i32, now: u64) -> Option<BufferSlot> {
        let mut s = self.pool.begin(w, h, now);
        if s.is_none() && (!self.waiting || self.ack_content) {
            // idle (or carrying a content ack) with every buffer busy: the compositor holds them, so the pool grows
            s = self.pool.begin_with(w, h, now, GROWN_BUFFERS);
        }
        if s.is_none() {
            self.starved = true;
            self.dirty = true;
        }
        s
    }

    /// Make slot `slot`'s buffer if it has none yet.
    fn ensure_buf(
        &mut self,
        me: &Arc<Mutex<Present>>,
        wire: &Wire,
        slot: &BufferSlot,
    ) -> ShellResult {
        if self.bufs.contains_key(&slot.id) {
            return Ok(());
        }
        let shm = wire.shm.as_ref().ok_or(ShellError::State)?;
        match ShmBuf::create(
            shm,
            &wire.mqh,
            &wire.rqh,
            slot.w,
            slot.h,
            (me.clone(), slot.id),
        ) {
            Ok(buf) => {
                self.bufs.insert(slot.id, buf);
                Ok(())
            }
            Err(_) => {
                self.pool.abandon(*slot);
                Err(ShellError::NoMem)
            }
        }
    }

    /// Send the recorded state this surface's next commit carries, right before it.  A commit with a `buffer` also
    /// takes the window geometry, and maps the surface instead of unmapping it; a bare one leaves the geometry
    /// recorded.  Objects destroyed since (a stacked child, its sibling) are skipped.  `true` when a top-level's
    /// geometry went out at a size of its own: not the compositor's newest suggestion, and not the size it had, which
    /// joins `echoes`.
    fn send_recorded(
        &mut self,
        buffer: bool,
        compositor: Option<&WlCompositor>,
        rqh: &QueueHandle<ReaderState>,
    ) -> bool {
        let (c, r, sent) = (&self.commit, &mut self.rec, &mut self.sent);
        let mut own = false;
        for (sub, sibling, above) in r.stack.drain(..) {
            if sub.is_alive() && sibling.is_alive() {
                if above {
                    sub.place_above(&sibling);
                } else {
                    sub.place_below(&sibling);
                }
            }
        }
        if let (Some((x, y)), Some(sub)) = (r.position.take(), &c.subsurface) {
            sub.set_position(x, y);
        }
        if let Some(rects) = r.input.take() {
            if rects.is_empty() {
                c.surface.set_input_region(None);
            } else if let Some(compositor) = compositor {
                let region = compositor.create_region(rqh, ());
                for r in &rects {
                    region.add(r.x, r.y, r.w, r.h);
                }
                c.surface.set_input_region(Some(&region));
                region.destroy();
            }
            sent.input = Some(rects);
        }
        if let (Some(factor), Some(alpha)) = (r.alpha.take(), &c.alpha) {
            alpha.set_multiplier(factor);
            sent.alpha = Some(factor);
        }
        if std::mem::take(&mut r.unmap) && !buffer {
            c.surface.attach(None, 0, 0);
        }
        if buffer
            && let Some(g) = r.geometry.take()
            && let Some(xdg) = &c.xdg
        {
            xdg.set_window_geometry(g.x, g.y, g.w, g.h);
            if let (Some(old), Some(suggested)) =
                (sent.geometry.map(|o| (o.w, o.h)), self.suggested)
                && old != (g.w, g.h)
                && suggested != (g.w, g.h)
            {
                own = true;
                if !self.echoes.contains(&old) {
                    self.echoes.push(old);
                }
            }
            sent.geometry = Some(g);
        }
        own
    }

    /// A root's re-arm, after a commit that asked for no frame callback: a callback and an empty commit, carrying
    /// nothing else.
    fn send_rearm(&mut self, me: &Arc<Mutex<Present>>, rqh: &QueueHandle<ReaderState>) {
        if !std::mem::take(&mut self.rec.rearm) || !self.waiting || self.root.is_some() {
            return;
        }
        self.newest_frame = Some(self.commit.surface.frame(rqh, me.clone()));
        self.commit.surface.commit();
    }

    /// Commit `buf` (pool slot `slot`) with `damage` (device pixels): the recorded ack, the recorded state, the
    /// viewport or buffer scale, attach and damage; for a root a frame callback and feedback when the commit shows
    /// content (its own, or a child's it applies).  A root's re-arm after it.
    fn commit_buffer(
        &mut self,
        me: &Arc<Mutex<Present>>,
        wire: &Wire,
        slot: BufferSlot,
        buf: &ShmBuf,
        damage: &[Rect],
    ) {
        // a buffer that was never written has no age: the whole of it is new
        let all = if slot.age == 0 {
            vec![Rect::new(Px(0), Px(0), Px(buf.w), Px(buf.h))]
        } else {
            merged(damage)
        };
        // the ack goes before anything the commit carries (a checker, and a compositor, read the order)
        if let Some(serial) = self.ack.take()
            && let Some(xdg) = &self.commit.xdg
        {
            xdg.ack_configure(serial);
        }
        let own = self.send_recorded(true, wire.compositor.as_ref(), &wire.rqh);
        let (surface, scale) = (&self.commit.surface, self.commit.scale120);
        if let Some(viewport) = &self.commit.viewport {
            // a destination the buffer maps onto exactly, the buffer cut to it when no logical size does (an odd
            // buffer at scale 2): never resampled; the source is set while it cuts, and unset once it no longer does
            let (lw, cw) = viewport_size(buf.w, scale);
            let (lh, ch) = viewport_size(buf.h, scale);
            let cut = (cw, ch) != (buf.w, buf.h);
            if cut {
                viewport.set_source(0.0, 0.0, f64::from(cw), f64::from(ch));
            } else if self.commit.cut.load(Ordering::Relaxed) {
                viewport.set_source(-1.0, -1.0, -1.0, -1.0);
            }
            self.commit.cut.store(cut, Ordering::Relaxed);
            viewport.set_destination(lw, lh);
            surface.set_buffer_scale(1);
        } else {
            surface.set_buffer_scale(((scale + 60) / 120).max(1) as i32);
        }
        surface.attach(Some(&buf.buffer), 0, 0);
        for r in &all {
            surface.damage_buffer(r.x, r.y, r.w, r.h);
        }
        // a size of the window's own: configures made before the compositor read it come before this commit is shown
        if own {
            self.echo_gen += 1;
            surface.frame(&wire.mqh, EchoFrame(me.clone(), self.echo_gen));
        }
        // only a root's commit with content (its own, or a child's it applies) is paced: the frame callback releases
        // the pacer, feedback is statistics
        let paced = self.root.is_none() && (!all.is_empty() || self.tree_content);
        if paced {
            self.newest_frame = Some(surface.frame(&wire.rqh, me.clone()));
            self.ask_feedback(wire, me);
            self.waiting = true;
            self.rec.rearm = false;
        }
        self.ack_content = false;
        self.owed = false;
        self.tree_content = false;
        self.commit.surface.commit();
        self.send_rearm(me, &wire.rqh);
        self.pool.submitted(slot);
        self.parent_shown((buf.w, buf.h));
    }

    /// A commit with no buffer, viewport or scale: a bare ack goes with it (a content ack waits for a buffer), and the
    /// recorded surface state.  No frame callback or feedback either, unless it is a root's commit that applies a
    /// child's buffer: that commit shows content, and paces the tree.  A root's re-arm goes after it, as a commit of
    /// its own, or is the only commit when nothing else is owed.
    fn commit_bare(&mut self, me: &Arc<Mutex<Present>>, wire: &Wire) {
        let child = self.root.is_some();
        let bare_ack = self.ack.is_some() && !self.ack_content;
        if !child && self.rec.rearm && self.waiting && !(self.owed || bare_ack || self.tree_content)
        {
            self.send_rearm(me, &wire.rqh);
            return;
        }
        if bare_ack
            && let Some(serial) = self.ack.take()
            && let Some(xdg) = &self.commit.xdg
        {
            xdg.ack_configure(serial);
        }
        self.send_recorded(false, wire.compositor.as_ref(), &wire.rqh);
        if std::mem::take(&mut self.tree_content) {
            self.newest_frame = Some(self.commit.surface.frame(&wire.rqh, me.clone()));
            self.ask_feedback(wire, me);
            self.waiting = true;
            self.rec.rearm = false;
        }
        self.owed = false;
        self.commit.surface.commit();
        self.send_rearm(me, &wire.rqh);
    }

    /// The popup was made again on the same surface with `xdg`: the recorded ack belongs to the destroyed
    /// `xdg_surface`, and the new one has had no configure.
    pub(crate) fn reset(&mut self, xdg: XdgSurface) {
        self.commit.xdg = Some(xdg);
        self.ack = None;
        self.ack_content = false;
        self.configured = false;
        self.mapped = false;
    }

    /// The window was made again on a new connection with the proxies in `commit` (a reconnect): it is back at its
    /// state at creation (unconfigured, unless a child; no ready bits, frame callback, feedback or ack owed), so
    /// nothing commits it before the new compositor's first configure, which is a content ack.  Its buffers and
    /// recorded state stay; what the old surface had been sent (input region, alpha, window geometry) is recorded
    /// again unless something newer is, and a child owes the commit that carries it.
    pub(crate) fn remade(&mut self, commit: Commit) {
        self.commit = commit;
        let (r, sent) = (&mut self.rec, &self.sent);
        r.stack.clear();
        r.rearm = false;
        r.input = r.input.take().or_else(|| sent.input.clone());
        r.alpha = r.alpha.or(sent.alpha);
        r.geometry = r.geometry.or(sent.geometry);
        let child = self.root.is_some();
        self.configured = child;
        self.mapped = false;
        self.owed = child;
        self.ack = None;
        self.ack_content = false;
        self.content_next = !child;
        self.waiting = false;
        self.newest_frame = None;
        self.starved = false;
        self.notified = false;
        self.suspended = false;
        self.tree_content = false;
        // the new compositor reports its own refresh, and has had no size of this window but the one sent again
        self.refresh_ns = 0;
        self.suggested = None;
        self.echoes.clear();
    }
}

impl MainState {
    /// Window `id`'s role is set up (`xdg` for a top-level or popup, `subsurface` for a child): its presenter state
    /// takes the commit-time proxies.
    pub(crate) fn present_register(
        &mut self,
        id: u64,
        xdg: Option<XdgSurface>,
        subsurface: Option<WlSubsurface>,
    ) {
        let Some(surface) = self.surfaces.get(&id).cloned() else {
            return;
        };
        let (viewport, scale120) = self
            .scales
            .get(&id)
            .map_or((None, SCALE_ONE), |s| (s.viewport(), s.scale120()));
        let commit = Commit {
            surface,
            xdg,
            subsurface,
            viewport,
            alpha: None,
            scale120,
            cut: Default::default(),
        };
        // a child (a sync subsurface) is paced by its tree's root, and posts nothing itself
        let p = if self.children.contains_key(&id) {
            let Some(root) = self.presents.get(&self.tree_root(id)).cloned() else {
                return;
            };
            Present::new(id, commit, None, Some(root))
        } else {
            Present::new(id, commit, self.shared.clone(), None)
        };
        self.presents.insert(id, Arc::new(Mutex::new(p)));
    }

    /// Window `id` was made again on the new connection (`xdg` for a top-level, `subsurface` for a child): its
    /// presenter state takes the new proxies and goes back to its state at creation (`Present::remade`).  Its scale
    /// stays, and an alpha object it had is made again when the compositor still has the protocol.
    pub(crate) fn present_again(
        &mut self,
        id: u64,
        xdg: Option<XdgSurface>,
        subsurface: Option<WlSubsurface>,
        qh: &QueueHandle<MainState>,
    ) {
        let (Some(surface), Some(present)) =
            (self.surfaces.get(&id).cloned(), self.presents.get(&id))
        else {
            return;
        };
        let viewport = self.scales.get(&id).and_then(|s| s.viewport());
        let mut p = lock(present);
        let alpha = match (&p.commit.alpha, &self.alpha_modifier) {
            (Some(_), Some(m)) => Some(m.get_surface(&surface, qh, ())),
            _ => None,
        };
        let commit = Commit {
            surface,
            xdg,
            subsurface,
            viewport,
            alpha,
            scale120: p.commit.scale120,
            // a new viewport has no source
            cut: Default::default(),
        };
        p.remade(commit);
    }

    pub(crate) fn present_of(&self, id: u64) -> Option<Arc<Mutex<Present>>> {
        self.presents.get(&id).cloned()
    }

    /// Popup `id` hangs on window `parent`: while that has shown no buffer, the popup shows none.
    pub(crate) fn present_after(&mut self, id: u64, parent: u64) {
        let (Some(popup), Some(parent)) = (self.present_of(id), self.present_of(parent)) else {
            return;
        };
        let mut parent = lock(&parent);
        if !parent.mapped {
            lock(&popup).awaits_parent = true;
        }
        parent.popups.retain(|p| !lock(p).retired);
        parent.popups.push(popup);
    }

    /// Popup `id`'s `place_gen`, read before a reposition goes out.
    pub(crate) fn present_place_gen(&self, id: u64) -> u64 {
        self.presents.get(&id).map_or(0, |p| lock(p).place_gen)
    }

    /// The configure of a reposition sent at `generation` is recorded: unless the parent changed since, or has never
    /// shown (generation 0), popup `id` may show.
    pub(crate) fn present_placed(&self, id: u64, generation: u64) {
        self.present_record(id, |p| {
            if p.awaits_parent && generation != 0 && p.place_gen == generation {
                p.awaits_parent = false;
                p.notify();
            }
        });
    }

    /// Record `f` on window `id`'s presenter state (nothing when `id` has none).
    pub(crate) fn present_record(&self, id: u64, f: impl FnOnce(&mut Present)) {
        if let Some(p) = self.presents.get(&id) {
            f(&mut lock(p));
        }
    }

    /// The root of window `id`'s tree: the nearest ancestor (or `id` itself) that is not a child.
    pub(crate) fn tree_root(&self, mut id: u64) -> u64 {
        while let Some(c) = self.children.get(&id) {
            id = c.parent;
        }
        id
    }

    /// Child `id`'s state waits for commits (B3: sync subsurfaces): `id`'s own when `own`, and every ancestor's up to
    /// the root, since a sync child's commit applies only with its parent's.  With `wake`, the root's pacer wakes
    /// (a root's own state too: its alpha).
    pub(crate) fn present_owe(&mut self, id: u64, own: bool, wake: bool) {
        let mut root = None;
        if own && let Some(present) = self.present_of(id) {
            lock(&present).owed = true;
            if !self.children.contains_key(&id) {
                root = Some(present);
            }
        }
        let mut cur = id;
        while let Some(parent) = self.children.get(&cur).map(|c| c.parent) {
            cur = parent;
            let Some(present) = self.present_of(cur) else {
                continue;
            };
            lock(&present).owed = true;
            if !self.children.contains_key(&cur) {
                root = Some(present);
            }
        }
        if wake && let Some(root) = root {
            lock(&root).notify();
        }
    }

    /// Record `serial`'s ack for window `id` (sent with the next commit) and wake the pacer.
    pub(crate) fn present_ack(&mut self, id: u64, serial: u32, content: bool) {
        let Some(present) = self.present_of(id) else {
            return;
        };
        let mut p = lock(&present);
        p.configured = true;
        p.unanswered = false;
        p.ack = Some(serial);
        // the first configure after a reconnect brings the picture back
        let remade = std::mem::take(&mut p.content_next);
        p.ack_content |= content || remade;
        p.notify();
    }

    /// Top-level `id`'s configure of size `size` (logical) and `states` was sent before the compositor read a size the
    /// window chose itself since, and asks for a size the compositor had of it before: the window keeps its own, the
    /// last one asked for.  Mutter answers a window's first buffer with a configure of that buffer's size; a frame
    /// resized meanwhile read it after its new size and went back.  Such a size is one the window's commits replaced
    /// while the newest has not been shown (`echoes`), or, while a size of its own is recorded and not yet committed,
    /// the one the compositor has.  A configure of the newest committed size shows the compositor has read it: the
    /// replaced sizes are forgotten.  A size the compositor sets (`COMPOSITOR_SIZED`: maximized, fullscreen, tiled, an
    /// interactive resize) is never one of those.
    pub(crate) fn present_stale(&self, id: u64, (w, h): (i32, i32), states: u32) -> bool {
        if w <= 0 || h <= 0 || states & COMPOSITOR_SIZED != 0 {
            return false;
        }
        let Some(present) = self.presents.get(&id) else {
            return false;
        };
        let mut p = lock(present);
        let size = |g: Option<Rect>| g.map(|g| (g.w, g.h));
        let (sent, recorded) = (size(p.sent.geometry), size(p.rec.geometry));
        let unsent = recorded.is_some() && recorded != sent && recorded != p.suggested;
        if recorded.or(sent) == Some((w, h)) {
            if !unsent {
                p.echoes.clear();
            }
            return false;
        }
        p.echoes.contains(&(w, h)) || (unsent && sent == Some((w, h)))
    }

    /// The compositor configured window `id` with `size` (logical, as reported to the host): note it and whether the
    /// window is suspended, and re-arm a waiting pacer.
    pub(crate) fn present_configured(&mut self, id: u64, size: (i32, i32), suspended: bool) {
        if !self.windows.contains_key(&id) {
            return;
        }
        let Some(present) = self.present_of(id) else {
            return;
        };
        let mut p = lock(&present);
        p.configured = true;
        p.unanswered = true;
        p.suggested = Some(size);
        let was = std::mem::replace(&mut p.suspended, suspended);
        drop(p);
        self.present_rearm(id);
        if was && !suspended {
            lock(&present).notify();
        }
    }

    /// A waiting pacer asks again (a frame callback and an empty commit, sent with its tree's next commit): the
    /// surface may have become visible, and the callback of the commit that waits may never have been answered.
    pub(crate) fn present_rearm(&mut self, id: u64) {
        if let Some(present) = self.presents.get(&id) {
            let mut p = lock(present);
            if p.waiting {
                p.rec.rearm = true;
                p.notify();
            }
        }
    }

    /// Window `id`'s scale changed: its next buffer's viewport and buffer scale follow.
    pub(crate) fn present_scale(&self, id: u64, scale120: u32) {
        self.present_record(id, |p| p.commit.scale120 = scale120);
    }
}

impl WaylandShell {
    /// The connection as commits use it.
    fn wire(&self) -> ShellResult<Arc<Wire>> {
        self.wire.clone().ok_or(ShellError::State)
    }

    /// The slot of window `id`'s begun buffer (`present_begin`), if one is begun.
    pub fn begun_slot(&self, id: WindowId) -> Option<usize> {
        let present = self.main.present_of(id)?;
        lock(&present).begun.map(|s| s.id)
    }

    /// Whether window `id`'s buffer `slot` is free: neither begun nor held by the compositor.
    pub fn buffer_free(&self, id: WindowId, slot: usize) -> bool {
        self.main
            .present_of(id)
            .is_some_and(|p| lock(&p).pool.is_free(slot))
    }

    /// The next frame's buffer for window `id`, `dev_w` x `dev_h` device pixels.
    pub(super) fn present_begin_impl(
        &mut self,
        id: WindowId,
        dev_w: i32,
        dev_h: i32,
    ) -> ShellResult<NhShellBuffer> {
        if !self.main.is_window(id) || dev_w <= 0 || dev_h <= 0 {
            return Err(ShellError::State);
        }
        let present = self.main.present_of(id).ok_or(ShellError::State)?;
        let wire = self.wire()?;
        let mut p = lock(&present);
        if !p.configured {
            return Err(ShellError::State);
        }
        let now = now_ns();
        p.reap(now);
        let slot = match p.begun.take() {
            // begun twice without a commit: the same buffer
            Some(s) if (s.w, s.h) == (dev_w, dev_h) => s,
            b => {
                if let Some(s) = b {
                    p.pool.abandon(s);
                }
                p.take_slot(dev_w, dev_h, now).ok_or(ShellError::State)?
            }
        };
        p.reap(now);
        p.ensure_buf(&present, &wire, &slot)?;
        p.begun = Some(slot);
        // what the host drew so far goes into this frame
        p.dirty = false;
        let b = &p.bufs[&slot.id];
        Ok(NhShellBuffer {
            pixels: b.pixels(),
            w: b.w,
            h: b.h,
            stride: b.stride,
            age: slot.age,
        })
    }

    /// Show the begun buffer of window `id`; `damage` is in device pixels.  The surface's recorded state goes right
    /// before the commit.
    pub(super) fn present_commit_impl(&mut self, id: WindowId, damage: &[Rect]) -> ShellResult {
        let present = self.main.present_of(id).ok_or(ShellError::State)?;
        let wire = self.wire()?;
        let mut p = lock(&present);
        if p.retired {
            return Err(ShellError::State);
        }
        let slot = p.begun.take().ok_or(ShellError::State)?;
        let buf = p.bufs.remove(&slot.id).ok_or(ShellError::State)?;
        p.commit_buffer(&present, &wire, slot, &buf, damage);
        p.bufs.insert(slot.id, buf);
        let root = p.root.clone();
        drop(p);
        if let Some(root) = root {
            // a sync child's buffer shows when every ancestor has committed after it, the root last
            lock(&root).tree_content = true;
            self.main.present_owe(id, false, false);
        }
        self.flush()
    }

    /// The host has drawn into window `id`: `FRAME_READY` comes when the pacer lets it present.  A child's drawing
    /// wakes its tree's root, which presents the tree.
    pub(super) fn window_dirty_impl(&mut self, id: WindowId) -> ShellResult {
        if !self.main.is_window(id) {
            return Err(ShellError::State);
        }
        let root = self.main.tree_root(id);
        let present = self.main.present_of(root).ok_or(ShellError::State)?;
        let mut p = lock(&present);
        p.dirty = true;
        p.notify();
        Ok(())
    }

    /// A bare commit of window `id` (`Present::commit_bare`).  A child's makes its ancestors owe one.
    pub(super) fn present_bare_impl(&mut self, id: WindowId) -> ShellResult {
        let present = self.main.present_of(id).ok_or(ShellError::State)?;
        let wire = self.wire()?;
        let mut p = lock(&present);
        if p.retired {
            return Err(ShellError::State);
        }
        let child = p.root.is_some();
        p.commit_bare(&present, &wire);
        drop(p);
        if child {
            self.main.present_owe(id, false, false);
        }
        self.flush()
    }

    /// The host took a `FRAME_READY` record: the pacer may post the next one.
    pub(super) fn frame_ready_taken(&mut self, ev: &Record) {
        if matches!(ev.event, ShellEvent::FrameReady)
            && let Some(p) = self.main.presents.get(&ev.window)
        {
            lock(p).notified = false;
        }
    }

    /// Whether the host may draw and present window `id` now.  A child is presented with its tree: it reports only
    /// `OWED`, its own surface owes a commit (before its parent's).
    pub(super) fn window_ready_impl(&mut self, id: WindowId) -> ShellResult<u32> {
        if !self.main.is_window(id) {
            return Err(ShellError::State);
        }
        Ok(self.main.presents.get(&id).map_or(0, |p| {
            let mut p = lock(p);
            if p.root.is_some() {
                return u32::from(p.owed) * NHSHELL_READY_OWED;
            }
            p.notified = false;
            let bits = p.ready();
            if bits & NHSHELL_READY_CONTENT != 0 {
                p.dirty = false;
            }
            bits
        }))
    }

    /// Test hook: (waiting for a frame callback, starved, feedback presented, feedback discarded) of window `id`.
    #[doc(hidden)]
    pub fn present_pacer(&self, id: WindowId) -> Option<(bool, bool, u32, u32)> {
        let p = lock(self.main.presents.get(&id)?);
        Some((p.waiting, p.starved, p.presented, p.discarded))
    }

    /// Housekeeping on the host's thread: free the buffers that sat idle past the pool's quiet period.
    pub(super) fn present_housekeeping(&mut self) {
        let now = now_ns();
        for p in self.main.presents.values() {
            lock(p).reap(now);
        }
    }

    /// Window `id` goes: `destroy` runs holding its presenter state, so nothing commits it meanwhile, and finds it
    /// retired after.  Its alpha object goes first, its buffers with it.
    pub(super) fn present_retire(&mut self, id: WindowId, destroy: impl FnOnce(&mut MainState)) {
        let own = self.main.presents.remove(&id);
        let mut p = own.as_ref().map(|p| lock(p));
        if let Some(p) = p.as_deref_mut() {
            p.retired = true;
            if let Some(a) = p.commit.alpha.take() {
                a.destroy();
            }
            p.clear();
        }
        destroy(&mut self.main);
    }

    /// Test hook: (live buffers, buffers freed so far, the size of the newest buffer's memfd) of window `id`.
    #[doc(hidden)]
    pub fn present_stats(&self, id: WindowId) -> Option<(usize, usize, usize)> {
        let p = lock(self.main.presents.get(&id)?);
        Some((p.bufs.len(), p.freed, p.bufs.values().map(|b| b.len).max()?))
    }

    /// Test hook: `f` of the buffers window `id` holds, called with its presenter state locked, so that no buffer is
    /// made or dropped meanwhile.
    #[doc(hidden)]
    pub fn present_buffers_with<R>(&self, id: WindowId, f: impl FnOnce(usize) -> R) -> Option<R> {
        let p = lock(self.main.presents.get(&id)?);
        Some(f(p.bufs.len()))
    }

    /// The buffer size for a logical size at window `id`'s current scale.
    pub fn present_buffer_size(&self, id: WindowId, logical_w: i32, logical_h: i32) -> (i32, i32) {
        let s = self
            .main
            .scales
            .get(&id)
            .map_or(SCALE_ONE, |s| s.scale120());
        buffer_size(logical_w, logical_h, s)
    }
}

fn frame_done(state: &mut ReaderState, window: u64, time_ns: u64, presented_ns: u64, refresh: u32) {
    let f = FrameDoneEv {
        presented_ns,
        refresh_ns: refresh,
    };
    state.post(Record::new(ShellEvent::FrameDone(f), window, time_ns));
}

/// A frame callback: the commit it was requested with has been shown (or is the compositor's to hold no longer).
impl Dispatch<WlCallback, Arc<Mutex<Present>>> for ReaderState {
    fn event(
        _: &mut Self,
        cb: &WlCallback,
        event: wl_callback::Event,
        present: &Arc<Mutex<Present>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            let mut p = lock(present);
            // only the newest commit's callback releases the pacer: an older one (a re-arm's, or the commit's before
            // it) says nothing of the commit that waits now
            if p.newest_frame.as_ref() != Some(cb) {
                return;
            }
            p.waiting = false;
            p.newest_frame = None;
            // nothing waits any more: a re-arm not sent yet has no callback to replace
            p.rec.rearm = false;
            // starved while waiting: the pacer is idle now, and an idle pacer grows the pool
            p.starved = false;
            p.notify();
        }
    }
}

/// Presentation feedback is statistics: `FRAME_DONE` says a frame was shown, and nothing waits for it.
impl Dispatch<WpPresentationFeedback, Arc<Mutex<Present>>> for ReaderState {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        present: &Arc<Mutex<Present>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut p = lock(present);
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } => {
                p.presented += 1;
                if refresh != 0 {
                    p.refresh_ns = refresh;
                }
                let secs = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                let t = secs * 1_000_000_000 + u64::from(tv_nsec);
                let window = p.window;
                drop(p);
                frame_done(state, window, t, t, refresh);
            }
            wp_presentation_feedback::Event::Discarded => {
                p.discarded += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, BufData> for ReaderState {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        (present, id): &BufData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            let mut p = lock(present);
            if let Some(b) = p.bufs.get(id) {
                let slot = BufferSlot {
                    id: *id,
                    age: 0,
                    w: b.w,
                    h: b.h,
                };
                p.pool.released(slot);
            }
            // a starved pacer leaves its state on a release; a starved child's draw waits in the host, so its root
            // presents the tree again
            if std::mem::take(&mut p.starved) {
                match p.root.clone() {
                    Some(root) => {
                        drop(p);
                        let mut r = lock(&root);
                        r.dirty = true;
                        r.notify();
                    }
                    None => p.notify(),
                }
            }
        }
    }
}

// on the main queue: after every configure the compositor sent before it showed the commit
impl Dispatch<WlCallback, EchoFrame> for MainState {
    fn event(
        _: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        data: &EchoFrame,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            let mut p = lock(&data.0);
            if p.echo_gen == data.1 {
                p.echoes.clear();
            }
        }
    }
}

delegate_noop!(MainState: WlShmPool);

/// `wp_presentation`'s one event, sent at its bind: the clock its feedback reports on.
impl Dispatch<WpPresentation, ()> for MainState {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let (wp_presentation::Event::ClockId { clk_id }, Some(shared)) = (event, &state.shared) {
            shared.presentation_clock.store(clk_id, Ordering::Relaxed);
        }
    }
}
// input regions made where the recorded state is sent
delegate_noop!(ReaderState: WlRegion);
