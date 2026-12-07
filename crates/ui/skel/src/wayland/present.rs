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
//! callback and leaves the state alone.  An ack never waits: it makes the pacer ready at once, in any state but starved.  A pacer
//! is starved when `present_begin` found every buffer busy and leaves that state on a release; when it is idle and
//! the two buffers are busy, the pool grows to three first.  A suspended window only acks.  A pacer that waits
//! re-arms (a callback and an empty commit) when a configure, the end of suspension, `wl_surface.enter` or a scale
//! change shows the surface may be visible again.  Presentation feedback never gates anything.  Callbacks, feedback
//! and releases run on the reader queue.  The buffer policy is `glitnir::pool`.
//!
//! A host that publishes (`publish.rs`) has the shell decide: `present_tree` is the present path's one rule, run at
//! the root's `FRAME_READY` (inline mode) or by the presenter thread (`presenter.rs`) when a pacer becomes ready.  For
//! it a content ack counts only once a packet published after the ack is in the fronts.
//!
//! **The tree owns its commit-time state.**  Once a window's role is set up (`present_register`), every request
//! whose effect waits for `wl_surface.commit` is recorded on its `Present` (position, stacking, input region, unmap,
//! alpha, window geometry, the re-arm) and sent right before the commit it belongs to, through the proxies in its
//! `Commit` record; only presenting commits a registered tree.  The host's thread keeps creating objects, setting
//! roles up, immediate requests and destroying, which happens under the tree's mutex (the root's `Present`) and
//! retires the window.  The root's `Present` also lists the tree's child windows, so that presenting needs nothing of
//! the host's state; the lock order is the root's mutex, then a child's.  It holds the root's content layers too
//! (`layers.rs`), committed with the descendants, before the root.
//!
//! **A child's transition** adds no way to commit.  While one runs the root's `ticking` turns each frame callback into
//! `dirty`, so the pacer wakes once per period: the presenter in thread mode, `FRAME_READY` inline.  The rest is the one
//! rule above: `present_tree` asks for the frame only once `ready_published` gives the tree `CONTENT`, so a tick waits
//! for the callback of the frame before it, and for a content ack's packet, and goes in the tree's commit that carries
//! the ack.  It damages the child's whole surface and is a buffer, a frame callback and feedback like any other drawing;
//! an occluded or suspended tree gets no ticks.  A hide unmaps as owed state in the commit after its end.  A child that
//! goes during its hide stays in its root's list as a *ghost*, under a key no window holds, without any of the host's
//! records; presenting destroys it, under the tree's mutex, at the end of the leg, and the host's thread when its parent
//! goes.
//!
//! **A child's backdrop** adds no way to commit either.  One that is not up to date makes the tree dirty, and is
//! recomputed when the gate is open for content, without the mutex: what changed is the child's damage, in the same tree
//! commit as the change beneath, so a pacer that waits holds the recompute back too.

use crate::api::*;
use crate::event::*;
use crate::wayland::conn::Shared;
use crate::wayland::layers::{ContentLayer, LayerJob};
use crate::wayland::presenter::{Counters, DEFAULT_REFRESH_NS, Link, Wire};
use crate::wayland::publish::{Fed, Mailbox, Stage};
use crate::wayland::reader::ReaderState;
use crate::wayland::scale::{SCALE_ONE, buffer_size, viewport_size};
use crate::wayland::shm::ShmBuf;
use crate::wayland::{MainState, WaylandShell};
use glitnir::geom::Rect;
use glitnir::pool::{BufferSlot, GROWN_BUFFERS, Pool, merged};
use kvardi::Px;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::Duration;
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

/// The proxies a window's commits go through, so that whoever presents needs nothing of the host's state.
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

/// Commits of registered trees made outside `present_tree`, for the test hook `commits_off_presenter`.
#[derive(Default)]
pub struct TreeCommits {
    off: u64,
}

/// A child window of a tree, as its root lists it.
#[derive(Clone)]
pub(crate) struct Kid {
    pub(crate) id: u64,
    pub(crate) parent: u64,
    pub(crate) present: Arc<Mutex<Present>>,
    /// The window is gone and its surface fades on: `id` is a key of the stage's, no window's.
    pub(crate) ghost: bool,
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
    /// The frame callback of a root's newest commit that asked for one, until it is done: the compositor has used
    /// that commit, and with it every older one (`NhShellPresenterStats::shown`).  An older callback's done says
    /// nothing of the newer commits.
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
    /// The display's presenter link: thread mode, and the host's waits for this mutex.
    link: Option<Arc<Link>>,
    /// Presentation feedback so far (statistics only).
    presented: u32,
    discarded: u32,
    /// Buffers freed by trimming or a resize.
    freed: usize,
    /// The mailbox's sequence number when the ack was recorded: a content ack goes with a packet published after it.
    ack_seq: u64,
    /// A top-level's configure came and the host has not answered it yet.
    unanswered: bool,
    /// A root: the newest packet published for its tree.
    published: u64,
    pub(crate) commit: Commit,
    pub(crate) rec: Recorded,
    sent: Sent,
    /// The window was made again after a reconnect: its next configure is a content ack, whatever the host's flag.
    content_next: bool,
    /// The window was destroyed (under the tree's mutex): nothing commits it any more.
    retired: bool,
    /// A root: its child windows, each with its parent.
    kids: Vec<Kid>,
    /// Bumped when the role objects are made again (a popup's): a buffer composed before is not committed after.
    epoch: u64,
    /// A root: when its gate last opened (a frame callback, the end of starvation), `CLOCK_MONOTONIC` ns.
    t_open_ns: u64,
    /// The refresh period presentation feedback reported (0: none yet).
    refresh_ns: u32,
    /// A root: its commits that showed something (`ShellBackend::draw_count`).
    draws: u64,
    /// A root: its windows that are their own outputs, each on a content layer (`layers.rs`).
    pub(crate) layers: Vec<ContentLayer>,
    /// A top-level: the size its newest configure asked for, logical ((0, 0): the window's own choice); none before
    /// its first configure on the connection.
    suggested: Option<(i32, i32)>,
    /// A top-level: the window-geometry sizes the compositor had of it before sizes it chose itself, kept until the
    /// newest such commit has been shown (its frame callback on the main queue, `echo_gen`) or a configure asks for
    /// that commit's size.  A configure of one of them was made before the compositor read that commit
    /// (`MainState::present_stale`).
    echoes: Vec<(i32, i32)>,
    echo_gen: u64,
    /// A root: a child's transition runs or waits for a frame, so a frame callback is drawn content.
    ticking: bool,
    /// A child: the host hid it and its hide has not unmapped yet.
    pub(crate) hiding: bool,
    /// A root: the presentation feedback asked for so far.
    asked: u64,
    /// A root: the number of the newest answer that reported a frame, that frame's time, and when the answer came
    /// (`CLOCK_MONOTONIC`, ours; `shown` is the size the compositor showed).
    fed_shown: u64,
    shown_ns: u64,
    shown_at: u64,
    /// A root: the newest answer said the frame was not shown.
    fed_discarded: bool,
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

/// Lock a presenter state.  A host thread's wait for it counts towards `main_wait_max_ns`.
pub(crate) fn lock(p: &Mutex<Present>) -> Locked<'_> {
    Locked::new(match p.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let t = Instant::now();
            let g = saman::lock(p);
            if let Some(link) = &g.link {
                link.note_wait(t.elapsed().as_nanos() as u64);
            }
            g
        }
    })
}

thread_local! {
    /// The presenter states this thread holds locked.
    static HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A presenter state locked (`lock`, `peek`): this thread holds one while it lives.
pub(crate) struct Locked<'a>(MutexGuard<'a, Present>);

impl<'a> Locked<'a> {
    fn new(g: MutexGuard<'a, Present>) -> Locked<'a> {
        HELD.with(|h| h.set(h.get() + 1));
        Locked(g)
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        HELD.with(|h| h.set(h.get() - 1));
    }
}

impl std::ops::Deref for Locked<'_> {
    type Target = Present;
    fn deref(&self) -> &Present {
        &self.0
    }
}

impl std::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Present {
        &mut self.0
    }
}

/// Presenting begins a compose or a flush, which no presenter state's lock may span (the host's thread would wait for
/// it): one that does counts in `locked_work`.
pub(crate) fn note_unlocked_work(stats: &Counters) {
    if HELD.with(|h| h.get() > 0) {
        Counters::add(&stats.locked_work, 1);
    }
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
        link: Option<Arc<Link>>,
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
            link,
            presented: 0,
            discarded: 0,
            freed: 0,
            ack_seq: 0,
            unanswered: false,
            published: 0,
            kids: Vec::new(),
            epoch: 0,
            t_open_ns: 0,
            refresh_ns: 0,
            draws: 0,
            layers: Vec::new(),
            suggested: None,
            echoes: Vec::new(),
            echo_gen: 0,
            ticking: false,
            hiding: false,
            asked: 0,
            fed_shown: 0,
            shown_ns: 0,
            shown_at: 0,
            fed_discarded: false,
        }
    }

    /// What the host may do now: `CONTENT` (draw and present a buffer: drawn content when idle and shown, or a content
    /// ack, which never waits), with `ACK` when a content ack is what waits, and `OWED` (a commit is owed: a bare ack
    /// or surface state, starved or not).
    fn ready(&self) -> u32 {
        self.ready_with(self.ack_content)
    }

    /// The recorded content ack waits for a packet published after it: until then the tree's picture is not drawn
    /// for that configure (the C gate's `!new_size_p`, moved to the publish).  `seq` is the newest packet that counts:
    /// for the host, the newest published; for presenting, the newest in the fronts.
    fn ack_held_at(&self, seq: u64) -> bool {
        self.ack_content && seq <= self.ack_seq
    }

    /// The recorded content ack takes any packet, also one published before it.
    pub(crate) fn any_packet(&mut self) {
        self.ack_seq = 0;
        self.notify();
    }

    /// The recorded content ack takes a packet published after `seq`, also one published before the ack.
    pub(crate) fn packet_after(&mut self, seq: u64) {
        self.ack_seq = self.ack_seq.min(seq);
        self.notify();
    }

    /// `ready` for a published tree whose newest packet in the fronts is `applied`: a content ack counts once a packet
    /// came after it, and while it waits no content goes (the configure's picture is not there yet); owed state may
    /// still go bare.
    fn ready_published(&self, applied: u64) -> u32 {
        let held = self.ack_held_at(applied);
        let bits = self.ready_with(self.ack_content && !held);
        if held {
            bits & NHSHELL_READY_OWED
        } else {
            bits
        }
    }

    /// The ready bits, with `content_ack` saying whether a recorded content ack may go now.
    fn ready_with(&self, content_ack: bool) -> u32 {
        let open = self.configured && !self.starved && !self.awaits_parent;
        let content_ack = open && content_ack;
        let content = content_ack || (open && self.dirty && !self.waiting && !self.suspended);
        // a re-arm waits for a content ack's commit, which asks for a callback itself (when a buffer is free)
        let rearm = self.rec.rearm && !(open && self.ack.is_some() && self.ack_content);
        let owed =
            self.configured && (self.owed || rearm || (self.ack.is_some() && !self.ack_content));
        u32::from(content) * NHSHELL_READY_CONTENT
            + u32::from(content_ack) * NHSHELL_READY_ACK
            + u32::from(owed) * NHSHELL_READY_OWED
    }

    /// The pacer is ready: in thread mode wake the presenter, else post `FRAME_READY` once until the host asks
    /// `window_ready`.
    fn notify(&mut self) {
        if self.ready() == 0 || self.root.is_some() {
            return;
        }
        if let Some(link) = self.link.as_ref().filter(|l| l.on()) {
            link.wake();
            return;
        }
        if let (false, Some(shared)) = (self.notified, &self.shared) {
            self.notified = true;
            shared.post(Record::new(ShellEvent::FrameReady, self.window, 0));
            shared.wake.signal();
        }
    }

    /// Presenting turned inline again: a ready root posts `FRAME_READY` afresh.
    pub(crate) fn renotify(&mut self) {
        self.notified = false;
        self.notify();
    }

    /// What presentation feedback said so far.
    fn fed(&self) -> Fed {
        Fed {
            period: match self.refresh_ns {
                0 => DEFAULT_REFRESH_NS,
                n => u64::from(n),
            },
            asked: self.asked,
            shown: self.fed_shown,
            shown_ns: self.shown_ns,
            shown_at: self.shown_at,
            discarded: self.fed_discarded,
            monotonic: self.shared.as_ref().is_none_or(|s| {
                s.presentation_clock.load(Ordering::Relaxed) == libc::CLOCK_MONOTONIC as u32
            }),
        }
    }

    /// Feedback for the coming commit (`Fed`).
    fn ask_feedback(&mut self, wire: &Wire, me: &Arc<Mutex<Present>>) {
        if let Some(pres) = &wire.presentation {
            pres.feedback(&self.commit.surface, &wire.rqh, me.clone());
            self.asked += 1;
        }
    }

    /// Destroy a ghost: what it kept for its fade, and its surface.
    fn bury(&mut self) {
        self.retired = true;
        self.clear();
        if let Some(a) = self.commit.alpha.take() {
            a.destroy();
        }
        if let Some(v) = self.commit.viewport.take() {
            v.destroy();
        }
        if let Some(s) = self.commit.subsurface.take() {
            s.destroy();
        }
        self.commit.surface.destroy();
    }

    /// The ghosts under window `id` go with it; their keys.
    fn bury_under(&mut self, id: u64) -> Vec<u64> {
        let mut keys = Vec::new();
        self.kids.retain(|k| {
            let under = k.ghost && k.parent == id;
            if under {
                lock(&k.present).bury();
                keys.push(k.id);
            }
            !under
        });
        keys
    }

    /// The connection is gone, and with it every ghost's objects.
    pub(crate) fn drop_ghosts(&mut self) {
        self.kids.retain(|k| {
            if k.ghost {
                lock(&k.present).release();
            }
            !k.ghost
        });
    }

    /// Drop the buffers the pool let go of.
    fn reap(&mut self, now: u64) {
        for s in self.pool.trim(now) {
            if self.bufs.remove(&s.id).is_some() {
                self.freed += 1;
            }
        }
    }

    /// Destroy every buffer and content layer (the buffers hold this state through their user data).
    pub fn clear(&mut self) {
        self.bufs.clear();
        self.begun = None;
        self.layers.clear();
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
    /// The content layers go; presenting promotes them again.
    pub(crate) fn reconnected(&mut self, me: &Arc<Mutex<Present>>, wire: &Wire) {
        self.layers.clear();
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

    /// A content layer's buffer came back: a layer starved for buffers presents the tree again.
    pub(crate) fn layer_released(&mut self, layer: u64, slot: usize) {
        let Some(l) = self.layers.iter_mut().find(|l| l.id == layer) else {
            return;
        };
        if l.released(slot) {
            self.dirty = true;
            self.t_open_ns = crate::wayland::publish::now_ns();
            self.notify();
        }
    }

    /// The shell closes: the buffers go (unmapped), and so do the links that a reference cycle through a buffer's or
    /// callback's user data would keep alive (the shared state's descriptors, the root presenter, the tree's
    /// children, the presenter link).
    pub(crate) fn release(&mut self) {
        self.drop_ghosts();
        self.clear();
        self.shared = None;
        self.root = None;
        self.kids.clear();
        self.link = None;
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
    /// nothing else.  `true` when sent.
    fn send_rearm(&mut self, me: &Arc<Mutex<Present>>, rqh: &QueueHandle<ReaderState>) -> bool {
        if !std::mem::take(&mut self.rec.rearm) || !self.waiting || self.root.is_some() {
            return false;
        }
        self.newest_frame = Some(self.commit.surface.frame(rqh, me.clone()));
        self.commit.surface.commit();
        true
    }

    /// Commit `buf` (pool slot `slot`) with `damage` (device pixels): the recorded ack unless `hold_ack`, the recorded
    /// state, the viewport or buffer scale, attach and damage; for a root a frame callback and feedback when the
    /// commit shows content (its own, or a child's it applies).  A root's re-arm after it.  The commits sent.
    fn commit_buffer(
        &mut self,
        me: &Arc<Mutex<Present>>,
        wire: &Wire,
        slot: BufferSlot,
        buf: &ShmBuf,
        damage: &[Rect],
        hold_ack: bool,
    ) -> u64 {
        // a buffer that was never written has no age: the whole of it is new
        let all = if slot.age == 0 {
            vec![Rect::new(Px(0), Px(0), Px(buf.w), Px(buf.h))]
        } else {
            merged(damage)
        };
        let ack = if hold_ack { None } else { self.ack.take() };
        // the ack goes before anything the commit carries (a checker, and a compositor, read the order)
        if let Some(serial) = ack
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
            self.draws += 1;
        }
        if !hold_ack {
            self.ack_content = false;
        }
        self.owed = false;
        self.tree_content = false;
        self.commit.surface.commit();
        let rearm = self.send_rearm(me, &wire.rqh);
        self.pool.submitted(slot);
        self.parent_shown((buf.w, buf.h));
        1 + u64::from(rearm)
    }

    /// A commit with no buffer, viewport or scale: a bare ack goes with it (a content ack waits for a buffer), and the
    /// recorded surface state.  No frame callback or feedback either, unless it is a root's commit that applies a
    /// child's buffer: that commit shows content, and paces the tree.  A root's re-arm goes after it, as a commit of
    /// its own, or is the only commit when nothing else is owed.  The commits sent.
    fn commit_bare(&mut self, me: &Arc<Mutex<Present>>, wire: &Wire) -> u64 {
        let child = self.root.is_some();
        let bare_ack = self.ack.is_some() && !self.ack_content;
        if !child && self.rec.rearm && self.waiting && !(self.owed || bare_ack || self.tree_content)
        {
            return u64::from(self.send_rearm(me, &wire.rqh));
        }
        if bare_ack
            && let Some(serial) = self.ack.take()
            && let Some(xdg) = &self.commit.xdg
        {
            xdg.ack_configure(serial);
        }
        self.send_recorded(false, wire.compositor.as_ref(), &wire.rqh);
        // a child's new state applies with this commit; a bare ack shows nothing
        if !child && (self.owed || self.tree_content) {
            self.draws += 1;
        }
        if std::mem::take(&mut self.tree_content) {
            self.newest_frame = Some(self.commit.surface.frame(&wire.rqh, me.clone()));
            self.ask_feedback(wire, me);
            self.waiting = true;
            self.rec.rearm = false;
        }
        self.owed = false;
        self.commit.surface.commit();
        1 + u64::from(self.send_rearm(me, &wire.rqh))
    }

    /// Window `id` owes a commit: a root's owed state or bare ack, a child's own surface state.
    fn owes(&self) -> bool {
        if self.root.is_some() {
            self.owed
        } else {
            self.ready() & NHSHELL_READY_OWED != 0
        }
    }

    /// The popup was made again on the same surface with `xdg`: the recorded ack belongs to the destroyed
    /// `xdg_surface`, and the new one has had no configure.
    pub(crate) fn reset(&mut self, xdg: XdgSurface) {
        self.commit.xdg = Some(xdg);
        self.ack = None;
        self.ack_content = false;
        self.configured = false;
        self.mapped = false;
        self.epoch += 1;
    }

    /// The window was made again on a new connection with the proxies in `commit` (a reconnect): it is back at its
    /// state at creation (unconfigured, unless a child; no ready bits, frame callback, feedback or ack owed), so
    /// nothing commits it before the new compositor's first configure, which is a content ack.  Its buffers, fronts
    /// and recorded state stay; what the old surface had been sent (input region, alpha, window geometry) is recorded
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
        // the new compositor reports its own refresh, has had no size of this window but the one sent again, and
        // answers nothing the old one was asked
        self.refresh_ns = 0;
        self.suggested = None;
        self.echoes.clear();
        self.asked = u64::from(self.presented) + u64::from(self.discarded);
        self.fed_discarded = false;
        self.ticking = false;
        self.hiding = false;
        self.epoch += 1;
    }
}

/// A buffer taken out of its window's pool for one frame, between the decision and the send.  Holding the buffer
/// keeps its mapping alive while it is composed, whatever happens to the window meanwhile.
struct Job {
    id: u64,
    /// The window's presenter state the buffer came from (an id can be reused meanwhile).
    present: Arc<Mutex<Present>>,
    epoch: u64,
    slot: BufferSlot,
    buf: ShmBuf,
    damage: Vec<Rect>,
}

impl Job {
    /// The buffer goes back to its window unused.
    fn put_back(self, p: &mut Present) {
        p.pool.abandon(self.slot);
        p.bufs.insert(self.slot.id, self.buf);
    }
}

/// The child windows of `id` in `kids`, in a stable order.
fn kids_of(kids: &[Kid], id: u64) -> Vec<&Kid> {
    let mut v: Vec<&Kid> = kids.iter().filter(|k| k.parent == id).collect();
    v.sort_unstable_by_key(|k| k.id);
    v
}

/// `id` or a drawable child window under it has damage waiting.
fn tree_damaged(stage: &Stage, kids: &[Kid], id: u64) -> bool {
    stage.damaged(id)
        || kids_of(kids, id)
            .into_iter()
            .any(|k| stage.drawable(k.id) && tree_damaged(stage, kids, k.id))
}

/// Take a buffer for surface `id`'s waiting damage out of its pool (`p`, locked).  `None` when it has nothing to
/// show or no buffer is free (that starves the tree; the release brings the draw back and the damage keeps waiting).
fn begin(
    stage: &Stage,
    wire: &Wire,
    id: u64,
    me: &Arc<Mutex<Present>>,
    p: &mut Present,
) -> Option<Job> {
    if p.retired || !p.configured {
        return None;
    }
    let (w, h, damage) = stage.next_frame(id)?;
    let now = now_ns();
    p.reap(now);
    let slot = p.take_slot(w, h, now)?;
    p.reap(now);
    p.ensure_buf(me, wire, &slot).ok()?;
    let buf = p.bufs.remove(&slot.id)?;
    Some(Job {
        id,
        present: me.clone(),
        epoch: p.epoch,
        slot,
        buf,
        damage,
    })
}

/// Take buffers for the child windows under `id`, deepest first, each when `draw` and it is drawable.
fn begin_kids(stage: &Stage, wire: &Wire, kids: &[Kid], id: u64, draw: bool, jobs: &mut Vec<Job>) {
    for k in kids_of(kids, id) {
        let d = draw && stage.drawable(k.id);
        begin_kids(stage, wire, kids, k.id, d, jobs);
        if d {
            let mut p = lock(&k.present);
            jobs.extend(begin(stage, wire, k.id, &k.present, &mut p));
        }
    }
}

fn take_job(jobs: &mut Vec<Job>, me: &Arc<Mutex<Present>>) -> Option<Job> {
    let at = jobs.iter().position(|j| Arc::ptr_eq(&j.present, me))?;
    Some(jobs.swap_remove(at))
}

/// Take buffers for root `root`'s content layers (`p`, the root's state, locked): a layer for each own output of the
/// newest scene that has none, the others marked leaving, then a buffer for each layer whose output has changes
/// waiting.
fn begin_layers(
    stage: &Stage,
    wire: &Wire,
    root: u64,
    me: &Arc<Mutex<Present>>,
    p: &mut Present,
) -> Vec<LayerJob> {
    if p.retired || !p.configured {
        return Vec::new();
    }
    let outs = stage.outputs(root);
    for l in &mut p.layers {
        l.leaving = !outs.iter().any(|(id, _)| *id == l.id);
    }
    for (id, _) in &outs {
        if !p.layers.iter().any(|l| l.id == *id)
            && let Some(l) = ContentLayer::new(*id, wire, &p.commit.surface)
        {
            p.layers.push(l);
        }
    }
    let (grow, now) = (!p.waiting, now_ns());
    let mut jobs = Vec::new();
    for l in p.layers.iter_mut().filter(|l| !l.leaving) {
        if let Some(pending) = stage.pending(root, l.id) {
            jobs.extend(l.begin(me, wire, pending, grow, now));
        }
    }
    jobs
}

/// The children of root `root` (`r`, locked) whose hide is over unmap: a null buffer with their next commit, which they
/// and their ancestors now owe.
fn owe_unmaps(stage: &mut Stage, root: u64, r: &mut Present, kids: &[Kid]) {
    for id in stage.take_unmaps(root) {
        let Some(k) = kids.iter().find(|k| k.id == id) else {
            continue;
        };
        let mut p = lock(&k.present);
        p.rec.unmap = true;
        p.hiding = false;
        p.owed = true;
        drop(p);
        let mut cur = k.parent;
        while let Some(a) = kids.iter().find(|a| a.id == cur) {
            lock(&a.present).owed = true;
            cur = a.parent;
        }
        r.owed = true;
    }
}

/// The tree's next frame goes (`r`, the root's state, locked): its transitions start, go on or end.  A ghost whose hide
/// ended is destroyed.
fn tick(stage: &mut Stage, root: u64, r: &mut Present) {
    for key in stage.tick(root, &r.fed()) {
        if let Some(at) = r.kids.iter().position(|k| k.id == key) {
            lock(&r.kids.remove(at).present).bury();
        }
        stage.forget(key);
    }
    let kids = r.kids.clone();
    owe_unmaps(stage, root, r, &kids);
}

/// Commit root `root`'s layer jobs before the root's commit (sync children apply with it), unmap the leaving layers
/// when the root's buffer goes in the same tree commit (`root_shows`: it shows their windows in the frame again), and
/// keep the layers right above the root, below its child windows, whenever the root's children are restacked.
/// `true` when a layer committed a buffer.
fn send_layers(
    stage: &mut Stage,
    wire: &Wire,
    root: u64,
    r: &mut Present,
    jobs: Vec<LayerJob>,
    root_shows: bool,
) -> bool {
    let scale = r.commit.scale120;
    let mut shown = false;
    for j in jobs {
        let Some(l) = r.layers.iter_mut().find(|l| l.id == j.layer) else {
            continue;
        };
        if l.leaving {
            l.put_back(j);
            continue;
        }
        let id = l.id;
        l.commit(j, wire, scale);
        stage.take_pending(root, id);
        shown = true;
    }
    let mut owed = shown;
    if root_shows {
        for l in r.layers.iter().filter(|l| l.leaving) {
            l.unmap();
            owed = true;
        }
    }
    let Present {
        layers,
        rec,
        commit,
        ..
    } = r;
    if !rec.stack.is_empty() || layers.iter().any(|l| !l.placed) {
        // after the children's moves: right above the root is below every child
        for l in layers.iter_mut().filter(|l| !l.leaving) {
            rec.stack
                .push((l.subsurface().clone(), commit.surface.clone(), true));
            l.placed = true;
            owed = true;
        }
    }
    r.tree_content |= shown;
    r.owed |= owed;
    shown
}

/// A commit of root `root`'s tree (`r`) showed published drawing: a frame for the presenter's timing.
fn count_frame(stage: &Stage, root: u64, r: &Present) {
    let start = stage.draw_start(root);
    if start == 0 {
        return;
    }
    let ready = start.max(r.t_open_ns);
    let refresh = match r.refresh_ns {
        0 => DEFAULT_REFRESH_NS,
        n => u64::from(n),
    };
    let now = crate::wayland::publish::now_ns();
    stage.stats.frame(now.saturating_sub(ready), refresh);
}

/// Commit the child windows under `id`, deepest first (a sync child shows once every ancestor committed after it):
/// each with its composed buffer, else bare when it owes a commit.  Each commit makes its ancestors owe one, and a
/// buffer makes the root's commit paced.  `r` is the locked root.  `true` when a child committed a buffer.
fn send_kids(
    stage: &mut Stage,
    wire: &Wire,
    kids: &[Kid],
    id: u64,
    r: &mut Present,
    jobs: &mut Vec<Job>,
) -> bool {
    let mut any = false;
    for k in kids_of(kids, id) {
        any |= send_kids(stage, wire, kids, k.id, r, jobs);
        let mut p = lock(&k.present);
        if p.retired {
            // its job, if any, drops with the others: the buffer goes with the window
            continue;
        }
        let mut buffer = false;
        if let Some(j) = take_job(jobs, &k.present) {
            if j.epoch == p.epoch {
                p.commit_buffer(&k.present, wire, j.slot, &j.buf, &j.damage, false);
                p.bufs.insert(j.slot.id, j.buf);
                stage.presented(k.id);
                buffer = true;
            } else {
                j.put_back(&mut p);
            }
        }
        let bare = !buffer && p.owed;
        if bare {
            p.commit_bare(&k.present, wire);
            stage.presented_bare();
        }
        drop(p);
        if !(buffer || bare) {
            continue;
        }
        any |= buffer;
        r.tree_content |= buffer;
        // every ancestor up to the root owes a commit now
        let mut cur = k.parent;
        while let Some(a) = kids.iter().find(|a| a.id == cur) {
            lock(&a.present).owed = true;
            cur = a.parent;
        }
        r.owed = true;
    }
    any
}

/// Present root `root`'s tree (`tree`, its `Present`) by the present path's rule; `true` when the root committed a
/// buffer.  Buffers when the fronts hold damage for a drawable surface or an eligible content ack waits, and the gate is
/// open (configured, a buffer free, and idle and shown unless the ack waives that): the child windows first, deepest
/// first, then the root, which composes its whole picture when the ack came with nothing drawn.  Otherwise bare
/// commits where one is owed (a bare ack, or surface state), deepest first, the root last.  Otherwise nothing.  A
/// content ack never rides a bare commit.
///
/// The decision and the sends run under the tree's mutex; composing runs between them without it, so the host's
/// thread never waits for a compose.  A tree retired meanwhile commits nothing; its buffers go.  `hold`: the test
/// hooks' wait between a compose and its send (the presenter's compose delay and gate).
pub(crate) fn present_tree(
    stage: &mut Stage,
    wire: &Wire,
    root: u64,
    tree: &Arc<Mutex<Present>>,
    hold: &dyn Fn(),
) -> bool {
    let applied = stage.applied(root);
    if stage.blur_due(root) {
        let open = {
            let mut r = lock(tree);
            r.dirty = true;
            !r.retired && r.ready_published(applied) & NHSHELL_READY_CONTENT != 0
        };
        if open {
            note_unlocked_work(&stage.stats);
            stage.blur(root);
        }
    }
    let mut jobs = Vec::new();
    let mut layer_jobs = Vec::new();
    {
        let mut r = lock(tree);
        if r.retired || wire.gone() {
            return false;
        }
        r.notified = false;
        let mut kids = r.kids.clone();
        if !ContentLayer::can(wire) {
            // no layer can show a window apart: the frame shows it
            stage.fold_outputs(root);
        }
        if r.ticking || stage.moving() {
            owe_unmaps(stage, root, &mut r, &kids);
            r.ticking = stage.work(root);
            r.dirty |= r.ticking;
        }
        // damage in the fronts, or a content layer's change, is drawn content, whenever its packet arrived
        if tree_damaged(stage, &kids, root) || stage.outputs_pending(root) {
            r.dirty = true;
        }
        let bits = r.ready_published(applied);
        // reporting content takes the draw
        if bits & NHSHELL_READY_CONTENT != 0 {
            r.dirty = false;
        }
        if bits == 0 {
            return false;
        }
        if bits & NHSHELL_READY_ACK != 0 {
            stage.damage_all_if_clean(root);
        }
        // the one place a transition gets a frame: the gate above is open for content
        if bits & NHSHELL_READY_CONTENT != 0 && r.ticking {
            tick(stage, root, &mut r);
            kids = r.kids.clone();
        }
        if bits & NHSHELL_READY_CONTENT != 0
            && (tree_damaged(stage, &kids, root) || stage.outputs_pending(root))
        {
            begin_kids(stage, wire, &kids, root, true, &mut jobs);
            jobs.extend(begin(stage, wire, root, tree, &mut r));
            layer_jobs = begin_layers(stage, wire, root, tree, &mut r);
        }
        if jobs.is_empty() && layer_jobs.is_empty() {
            return send(stage, wire, root, tree, &mut r, applied, jobs, layer_jobs);
        }
    }
    note_unlocked_work(&stage.stats);
    for j in &jobs {
        let buf = NhShellBuffer {
            pixels: j.buf.pixels(),
            w: j.buf.w,
            h: j.buf.h,
            stride: j.buf.stride,
            age: j.slot.age,
        };
        stage.compose(j.id, &buf);
    }
    for j in &layer_jobs {
        j.draw(stage, root);
    }
    hold();
    let mut r = lock(tree);
    send(stage, wire, root, tree, &mut r, applied, jobs, layer_jobs)
}

/// Root `root`'s tree (`tree`) holds something presenting would send: recorded surface state or a bare ack (`owes`),
/// a content ack whose picture is in the fronts, or a child's buffer the root has not applied yet.  A content ack held
/// for a packet not published yet waits for the host, not for presenting: that packet's number is behind `presented`
/// until its commit.  A retired tree holds nothing, and neither does one before its first configure (nothing of it can
/// go until then).  Second: the compositor has not used the root's newest commit yet (its frame callback is not done),
/// unless the window is not shown (suspended), where no callback comes.
/// A lock that is busy counts as waiting: the fence never waits for one (the host may hold it), and whoever holds it
/// wakes presenting again when it is done.
fn tree_waits(stage: &Stage, root: u64, tree: &Arc<Mutex<Present>>) -> (bool, bool) {
    let Some(r) = peek(tree) else {
        return (true, true);
    };
    if r.retired {
        return (false, false);
    }
    let ack = r.ack.is_some() && !r.ack_held_at(stage.applied(root));
    let waits = r.owes()
        || ack
        || (r.configured && r.tree_content)
        || r.kids
            .iter()
            .any(|k| peek(&k.present).is_none_or(|p| !p.retired && p.owes()));
    (waits, r.newest_frame.is_some() && !r.suspended)
}

/// `p` locked if no one holds it, else `None`.
fn peek(p: &Mutex<Present>) -> Option<Locked<'_>> {
    match p.try_lock() {
        Ok(g) => Some(Locked::new(g)),
        Err(TryLockError::Poisoned(e)) => Some(Locked::new(e.into_inner())),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// `Stage::note_presented` for the trees in `roots` (the presenter's list): whether one holds anything to send, and
/// whether one's newest commit is not used yet.
pub(crate) fn note_presented(stage: &Stage, mail: &Mailbox, roots: &[(u64, Arc<Mutex<Present>>)]) {
    stage.note_presented(mail, |s| {
        roots.iter().fold((false, false), |(w, u), (id, tree)| {
            let (tw, tu) = tree_waits(s, *id, tree);
            (w || tw, u || tu)
        })
    });
}

/// `present_tree`'s send phase, under the tree's mutex: the child windows and the content layers, then the root.  A
/// tree retired meanwhile commits nothing; its layers' buffers went with it.
#[allow(clippy::too_many_arguments)]
fn send(
    stage: &mut Stage,
    wire: &Wire,
    root: u64,
    tree: &Arc<Mutex<Present>>,
    r: &mut Present,
    applied: u64,
    mut jobs: Vec<Job>,
    layer_jobs: Vec<LayerJob>,
) -> bool {
    if r.retired {
        return false;
    }
    if wire.gone() {
        // the connection went during the compose: nothing goes on it, and the damage waits for the new one
        put_back_all(tree, r, jobs, layer_jobs);
        return false;
    }
    let kids = r.kids.clone();
    let kids_shown = send_kids(stage, wire, &kids, root, r, &mut jobs);
    let root_shows = r.configured
        && jobs
            .iter()
            .any(|j| Arc::ptr_eq(&j.present, tree) && j.epoch == r.epoch);
    let layered = send_layers(stage, wire, root, r, layer_jobs, root_shows);
    let mut shown = false;
    if let Some(j) = take_job(&mut jobs, tree) {
        let held = r.ack_held_at(applied);
        // a configure read during the compose holds the ack the commit would carry.  A window's first buffer goes with
        // one (without, it is what xdg-shell calls unconfigured).  So does a new size: the ack the picture was drawn for
        // was replaced, and with no ack the size shows no configure's.  Over a configure the host has not answered,
        // a new size waits too: a compositor reads it as the client's own resize (sway then drops the one it asked for)
        let acked = if r.mapped {
            (j.buf.w, j.buf.h) == r.shown || (!held && !r.unanswered)
        } else {
            r.ack.is_some() && !held
        };
        if j.epoch == r.epoch && r.configured && acked {
            r.commit_buffer(tree, wire, j.slot, &j.buf, &j.damage, held);
            r.bufs.insert(j.slot.id, j.buf);
            count_frame(stage, root, r);
            stage.presented(root);
            // the leaving layers' unmaps applied with this commit: their objects go now
            r.layers.retain(|l| !l.leaving);
            shown = true;
        } else {
            j.put_back(r);
        }
    }
    if !shown && layered {
        count_frame(stage, root, r);
        stage.presented_layers(root);
    }
    if !shown && r.owes() {
        r.commit_bare(tree, wire);
        stage.presented_bare();
    }
    if kids_shown {
        stage.kids_shown(root);
    }
    // a child's job left over (the child went meanwhile, or its buffer could not be committed) goes back or drops
    put_back_all(tree, r, jobs, Vec::new());
    // after the commits: the callback of a transition's last frame wakes nobody
    r.ticking = r.ticking && stage.work(root);
    shown
}

/// Jobs that are not committed go back to their windows unused (`r` is the locked root, `tree` its handle), unless
/// the window went or was made again meanwhile; the content layers' too.
fn put_back_all(
    tree: &Arc<Mutex<Present>>,
    r: &mut Present,
    jobs: Vec<Job>,
    layer_jobs: Vec<LayerJob>,
) {
    for j in layer_jobs {
        if let Some(l) = r.layers.iter_mut().find(|l| l.id == j.layer) {
            l.put_back(j);
        }
    }
    for j in jobs {
        if Arc::ptr_eq(&j.present, tree) {
            if j.epoch == r.epoch {
                j.put_back(r);
            }
            continue;
        }
        let present = j.present.clone();
        let mut p = lock(&present);
        if !p.retired && p.epoch == j.epoch {
            j.put_back(&mut p);
        }
    }
}

impl MainState {
    /// Window `id`'s role is set up (`xdg` for a top-level or popup, `subsurface` for a child): its presenter state
    /// takes the commit-time proxies, and from now on only presenting commits it.  A child joins its root's list, a
    /// root the presenter's.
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
        if let Some(parent) = self.children.get(&id).map(|c| c.parent) {
            let Some(root) = self.presents.get(&self.tree_root(id)).cloned() else {
                return;
            };
            let p = Arc::new(Mutex::new(Present::new(
                id,
                commit,
                None,
                Some(root.clone()),
                self.link.clone(),
            )));
            lock(&root).kids.push(Kid {
                id,
                parent,
                present: p.clone(),
                ghost: false,
            });
            self.presents.insert(id, p);
        } else {
            let p = Arc::new(Mutex::new(Present::new(
                id,
                commit,
                self.shared.clone(),
                None,
                self.link.clone(),
            )));
            if let Some(link) = &self.link {
                link.add_root(id, p.clone());
            }
            self.presents.insert(id, p);
        }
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

    fn present_of(&self, id: u64) -> Option<Arc<Mutex<Present>>> {
        self.presents.get(&id).cloned()
    }

    /// Root `id`'s commits that showed something.
    pub(crate) fn present_draws(&self, id: u64) -> Option<u64> {
        self.presents.get(&id).map(|p| lock(p).draws)
    }

    /// The alpha the compositor applies to window `id`'s surface, the newest the host asked for.
    pub(crate) fn present_alpha(&self, id: u64) -> Option<u32> {
        let p = lock(self.presents.get(&id)?);
        p.rec.alpha.or(p.sent.alpha)
    }

    /// Where window `id`'s window geometry starts in its surface, logical pixels.
    pub(crate) fn present_geometry_origin(&self, id: u64) -> (i32, i32) {
        self.presents
            .get(&id)
            .and_then(|p| {
                let p = lock(p);
                p.rec.geometry.or(p.sent.geometry)
            })
            .map_or((0, 0), |g| (g.x, g.y))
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
    /// (a root's own state too: its alpha).  The state is a request (`Mailbox::bump`), numbered once every window
    /// owes its commit and before the wake, so that the turn the wake runs reads a number that counts it.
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
        self.mailbox.bump();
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
        if remade {
            // the tree could not commit before this configure: its frames are timed from here, not from their publish
            p.t_open_ns = crate::wayland::publish::now_ns();
        }
        // a bare ack asks for no picture: a content ack under it still takes the packet that came after that one
        if content || remade {
            p.ack_seq = self.mailbox.seq();
        }
        // the ack is a request: numbered once recorded and before the wake (`present_owe`)
        self.mailbox.bump();
        p.notify();
    }

    /// Root `root`'s recorded content ack waits for a packet published after it.
    pub(crate) fn present_wants_packet(&mut self, root: u64) -> bool {
        self.present_of(root).is_some_and(|p| {
            let p = lock(&p);
            p.ack_held_at(p.published)
        })
    }

    /// Packet `seq` of root `root`'s tree is published (`damaged`: it shows something new): the pacer wakes.
    pub(crate) fn present_published(&mut self, root: u64, seq: u64, damaged: bool) {
        let Some(present) = self.present_of(root) else {
            return;
        };
        let mut p = lock(&present);
        p.published = seq;
        p.dirty |= damaged;
        p.notify();
    }

    /// A publish of root `root`'s tree had nothing new to show: the pacer wakes if the tree owes a commit (what the
    /// host's publish step recorded waits for its publish, `ShellBackend::set_child_place`), which goes bare.
    pub(crate) fn present_nothing_new(&mut self, root: u64) {
        let Some(present) = self.present_of(root) else {
            return;
        };
        let mut p = lock(&present);
        if p.owes() {
            p.notify();
        }
    }

    /// Top-level `id`'s configure of size `size` (logical) and `states` was sent before the compositor read a size the
    /// window chose itself since, and asks for a size the compositor had of it before: the window keeps its own, the
    /// last one asked for.  Mutter answers a window's first buffer with a configure of that buffer's size; a frame
    /// resized meanwhile (`set-frame-size` right after `make-frame`) read it after its new size and went back.  Such a
    /// size is one the window's commits replaced while the newest has not been shown (`echoes`), or, while a size of
    /// its own is recorded and not yet committed, the one the compositor has.  A configure of the newest committed
    /// size shows the compositor has read it: the replaced sizes are forgotten.  A size the compositor sets
    /// (`COMPOSITOR_SIZED`: maximized, fullscreen, tiled, an interactive resize) is never one of those.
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

    /// Root `root`'s tree has something new for a transition: its pacer wakes now if it can, or at its frame callback.
    pub(crate) fn present_tick(&mut self, root: u64) {
        self.present_record(root, |p| {
            p.ticking = true;
            p.dirty = true;
            p.notify();
        });
    }

    /// Child `id`'s hide has not unmapped yet.
    pub(crate) fn present_hiding(&self, id: u64) -> bool {
        self.presents.get(&id).is_some_and(|p| lock(p).hiding)
    }
}

impl WaylandShell {
    /// The connection as presenting uses it.
    fn wire(&self) -> ShellResult<Arc<Wire>> {
        self.link.wire().ok_or(ShellError::State)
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

    /// The next frame's buffer for window `id`, `dev_w` x `dev_h` device pixels.  `State` in thread mode: the
    /// presenter thread is then the only one that commits.
    pub(super) fn present_begin_impl(
        &mut self,
        id: WindowId,
        dev_w: i32,
        dev_h: i32,
    ) -> ShellResult<NhShellBuffer> {
        if self.link.on() || !self.main.is_window(id) || dev_w <= 0 || dev_h <= 0 {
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
        if self.link.on() {
            return Err(ShellError::State);
        }
        let present = self.main.present_of(id).ok_or(ShellError::State)?;
        let wire = self.wire()?;
        let mut p = lock(&present);
        if p.retired {
            return Err(ShellError::State);
        }
        let slot = p.begun.take().ok_or(ShellError::State)?;
        let buf = p.bufs.remove(&slot.id).ok_or(ShellError::State)?;
        let n = p.commit_buffer(&present, &wire, slot, &buf, damage, false);
        p.bufs.insert(slot.id, buf);
        self.tree_commits.off += n;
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

    /// A bare commit of window `id` (`Present::commit_bare`).  A child's makes its ancestors owe one.  `State` in
    /// thread mode.
    pub(super) fn present_bare_impl(&mut self, id: WindowId) -> ShellResult {
        if self.link.on() {
            return Err(ShellError::State);
        }
        let present = self.main.present_of(id).ok_or(ShellError::State)?;
        let wire = self.wire()?;
        let mut p = lock(&present);
        if p.retired {
            return Err(ShellError::State);
        }
        let child = p.root.is_some();
        self.tree_commits.off += p.commit_bare(&present, &wire);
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

    /// Present root `root`'s tree by the present path's rule, at its `FRAME_READY` (inline mode; `State` in thread
    /// mode).  `true` when the root committed a buffer.
    pub(super) fn present_tree_impl(&mut self, root: WindowId) -> ShellResult<bool> {
        if self.link.on() {
            return Err(ShellError::State);
        }
        if !self.main.is_window(root) || self.main.children.contains_key(&root) {
            return Err(ShellError::State);
        }
        let wire = self.wire()?;
        let stage = self.presenting.stage.as_mut().ok_or(ShellError::State)?;
        stage.drain(&self.main.mailbox);
        let Some(tree) = self.main.presents.get(&root).cloned() else {
            return Ok(false);
        };
        let shown = present_tree(stage, &wire, root, &tree, &|| {});
        let flushed = wire.shared.host_flush(&wire.conn);
        stage.flushed();
        flushed?;
        Ok(shown)
    }

    /// Test hook: (waiting for a frame callback, starved, feedback presented, feedback discarded) of window `id`.
    #[doc(hidden)]
    pub fn present_pacer(&self, id: WindowId) -> Option<(bool, bool, u32, u32)> {
        let p = lock(self.main.presents.get(&id)?);
        Some((p.waiting, p.starved, p.presented, p.discarded))
    }

    /// Test hook: root `id`'s tree has a transition to run on (its frame callbacks turn into frames).  False only once
    /// the frame that ended the last one is committed.
    #[doc(hidden)]
    pub fn motion_ticking(&self, id: WindowId) -> bool {
        self.main.presents.get(&id).is_some_and(|p| lock(p).ticking)
    }

    /// Housekeeping on the host's thread: free the buffers that sat idle past the pool's quiet period.
    pub(super) fn present_housekeeping(&mut self) {
        let now = now_ns();
        for p in self.main.presents.values() {
            lock(p).reap(now);
        }
        self.publish_trim(crate::wayland::publish::now_ns());
    }

    /// Window `id` goes: `destroy` runs holding its tree's mutex (the root's), so whoever presents the tree is never
    /// between its decision and its commit meanwhile, and finds `id` retired after.  Its alpha object goes first, its
    /// buffers and its front with it; a child leaves its root's list, a root the presenter's.
    pub(super) fn present_retire(&mut self, id: WindowId, destroy: impl FnOnce(&mut MainState)) {
        let root = self.main.tree_root(id);
        let tree = self.main.present_of(root);
        let own = self.main.presents.remove(&id);
        let ghosts;
        {
            let mut tree = tree.as_ref().map(|t| lock(t));
            let mut own = own.as_ref().filter(|_| root != id).map(|p| lock(p));
            if let Some(t) = tree.as_deref_mut()
                && root != id
            {
                t.kids.retain(|k| k.id != id);
            }
            let p = if root == id {
                tree.as_deref_mut()
            } else {
                own.as_deref_mut()
            };
            if let Some(p) = p {
                p.retired = true;
                if let Some(a) = p.commit.alpha.take() {
                    a.destroy();
                }
                p.clear();
            }
            // a ghost dies with its parent, before the parent's surface goes
            ghosts = tree
                .as_deref_mut()
                .map_or_else(Vec::new, |t| t.bury_under(id));
            destroy(&mut self.main);
        }
        if root == id
            && let Some(t) = &tree
        {
            self.link.remove_root(t);
        }
        for key in ghosts {
            self.publish_forget(key);
        }
        self.publish_forget(id);
    }

    /// Child `id` goes during its hide leg: its id and the host's records of it go now (`destroy`, under the tree's
    /// mutex), and its surface stays in the tree under a new key, taking no input, until the leg ends.  Ghosts under it
    /// die.
    pub(super) fn present_ghost(&mut self, id: WindowId, destroy: impl FnOnce(&mut MainState)) {
        let root = self.main.tree_root(id);
        let tree = self.main.present_of(root);
        let own = self.main.presents.remove(&id);
        self.main.next_id = self.main.next_id.max(1 << 32) + 1;
        let key = self.main.next_id;
        let mut ghosts = Vec::new();
        {
            let mut tree = tree.as_ref().map(|t| lock(t));
            if let Some(t) = tree.as_deref_mut() {
                ghosts = t.bury_under(id);
                if let Some(k) = t.kids.iter_mut().find(|k| k.id == id) {
                    k.id = key;
                    k.ghost = true;
                }
            }
            if let Some(p) = &own {
                let mut p = lock(p);
                p.rec.input = Some(vec![Rect::new(Px(0), Px(0), Px(0), Px(0))]);
                p.owed = true;
            }
            destroy(&mut self.main);
        }
        for g in ghosts {
            self.publish_forget(g);
        }
        self.publish_ghost(root, id, key);
    }

    /// Test hook: commits of registered trees made outside `present_tree` (by `present_commit`, `present_bare`, or
    /// anything that sends on its own).
    #[doc(hidden)]
    pub fn commits_off_presenter(&self) -> u64 {
        self.tree_commits.off
    }

    /// Test hook: hold window `id`'s tree mutex on another thread for `ms`, as a presenter between its decision and
    /// its commit does; returns once it is held, with the thread to join.
    #[doc(hidden)]
    pub fn hold_tree(&self, id: WindowId, ms: u64) -> Option<std::thread::JoinHandle<()>> {
        let tree = self.main.present_of(self.main.tree_root(id))?;
        let (tx, rx) = std::sync::mpsc::channel();
        let held = saman::spawn_thread("skel-thread", move || {
            let _held = lock(&tree);
            let _receiver_gone = tx.send(());
            stund::sleep_blocking(Duration::from_millis(ms));
        })
        .unwrap();
        let _sender_gone = rx.recv();
        Some(held)
    }

    /// Test hook: (live buffers, buffers freed so far, the size of the newest buffer's memfd) of window `id`.
    #[doc(hidden)]
    pub fn present_stats(&self, id: WindowId) -> Option<(usize, usize, usize)> {
        let p = lock(self.main.presents.get(&id)?);
        Some((p.bufs.len(), p.freed, p.bufs.values().map(|b| b.len).max()?))
    }

    /// Test hook: `f` of the buffers window `id` and its content layers hold, called with its tree's mutex held, so that
    /// presenting makes or drops none of them meanwhile.
    #[doc(hidden)]
    pub fn present_buffers_with<R>(&self, id: WindowId, f: impl FnOnce(usize) -> R) -> Option<R> {
        let p = lock(self.main.presents.get(&id)?);
        let layers: usize = p.layers.iter().map(|l| l.info().3.len()).sum();
        Some(f(p.bufs.len() + layers))
    }

    /// Test hook: root `id`'s content layers, each as (surface id, view offset, ring height, each buffer's resident
    /// 512-byte blocks).
    #[doc(hidden)]
    pub fn content_layers(&self, id: WindowId) -> Vec<(u64, i32, i32, Vec<u64>)> {
        self.main.presents.get(&id).map_or_else(Vec::new, |p| {
            lock(p).layers.iter().map(ContentLayer::info).collect()
        })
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
            p.t_open_ns = crate::wayland::publish::now_ns();
            // a running transition's next frame is drawn content, with nothing else to wake it
            p.dirty |= p.ticking;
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
                p.fed_shown = u64::from(p.presented) + u64::from(p.discarded);
                p.shown_ns = t;
                p.shown_at = crate::wayland::publish::now_ns();
                p.fed_discarded = false;
                let window = p.window;
                drop(p);
                frame_done(state, window, t, t, refresh);
            }
            wp_presentation_feedback::Event::Discarded => {
                p.discarded += 1;
                p.fed_discarded = true;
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
                let now = crate::wayland::publish::now_ns();
                match p.root.clone() {
                    Some(root) => {
                        drop(p);
                        let mut r = lock(&root);
                        r.dirty = true;
                        r.t_open_ns = now;
                        r.notify();
                    }
                    None => {
                        p.t_open_ns = now;
                        p.notify();
                    }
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
