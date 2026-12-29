//! The buffers of a window whose pictures are painted straight into the memory that the compositor reads.
//!
//! [`Pool`] is the one owner of a buffer's state: who may write into it, what its pixels are, and what it lacks. It knows no
//! Wayland: the shell makes the memory and the protocol objects, and tells the pool what the compositor said. Three names:
//!
//! - the **source** is the buffer that was committed last: the next picture is made from it;
//! - the **target** is the buffer that the next picture is painted into. It is never the source, also when the compositor gave
//!   the source back early ([`crate::slots`] has the rule of the choice);
//! - the **leases** ([`Leases`]) are a counted hold on the memory of both, for the whole paint. The memory goes when the last
//!   hold on it ends, whatever happens to the buffer meanwhile.
//!
//! | State | Pixels | Who writes them | Goes to |
//! |---|---|---|---|
//! | free | known or not | nobody | begun |
//! | begun: the target | not known from the first write on | who has the leases | held by [`Pool::commit`]; free by [`Pool::give_back`] |
//! | held | known; an older one owes the damage of the commits since | nobody | free by [`Pool::released`] |
//! | gone | - | who still has a lease | the memory goes with the last lease |
//!
//! A picture that was begun and not committed leaves pixels that no commit describes: the buffer owes everything then, so it
//! can never look right by its age. One target is open at a time. Nothing here waits: with no buffer free there is no picture,
//! and the next release is the moment for one. Buffers that were idle for more than [`IDLE_NS`] go, all but the newest.

use crate::geom::Rect;
use crate::prim::Target;
use crate::slots::{Rules, Slots};
use kvardi::Px;
use std::ptr::NonNull;
use std::sync::{Arc, Weak};

/// A quiet period after which idle buffers are released (2 s).
pub const IDLE_NS: u64 = 2_000_000_000;
/// The most buffers of a window: the source, one that the compositor still holds, and the target.
pub const MAX_BUFFERS: usize = 3;
/// The damage of more rectangles than this becomes its bounding box (as the damage tracker's merge).
pub const MAX_RECTS: usize = 32;

/// The pixels of one buffer: premultiplied ARGB words, `stride` words from one row to the next. Whoever made the memory
/// frees it when the value is dropped.
pub struct Memory {
    px: NonNull<u32>,
    stride: usize,
    w: i32,
    h: i32,
    _owner: Box<dyn Send + Sync>,
}

// SAFETY: the words are plain memory that OWNER keeps for as long as the value lives. They are reached only through
// `Leases`, of which there is one for a buffer that may be written ([`Pool::begin`]).
unsafe impl Send for Memory {}
// SAFETY: as above: a shared `Memory` gives out no pixels.
unsafe impl Sync for Memory {}

impl Memory {
    /// The `h` rows of `stride` words at PX, which OWNER keeps and frees when it is dropped.
    ///
    /// # Safety
    /// PX must be valid for reads and writes of `stride * h` words until OWNER is dropped, and nothing else in this process
    /// may write there or hold a reference to it.
    pub unsafe fn new(
        px: NonNull<u32>,
        stride: usize,
        (w, h): (i32, i32),
        owner: impl Send + Sync + 'static,
    ) -> Memory {
        Memory {
            px,
            stride,
            w: w.max(0),
            h: h.max(0),
            _owner: Box::new(owner),
        }
    }

    /// A buffer of plain memory, for a picture that no compositor reads.
    pub fn plain(w: i32, h: i32) -> Memory {
        let (w, h) = (w.max(1), h.max(1));
        let mut words = vec![0u32; w as usize * h as usize];
        let px = NonNull::from(words.as_mut_slice()).cast();
        // SAFETY: the vector has `w * h` words and is never touched again but to free it.
        unsafe { Memory::new(px, w as usize, (w, h), words) }
    }

    fn words(&self) -> usize {
        self.stride * self.h as usize
    }
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Memory({}x{}, stride {})", self.w, self.h, self.stride)
    }
}

/// The picture that is on the screen, to read from: rows of `stride` words, as large as the target.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub px: &'a [u32],
    pub stride: usize,
}

/// What a paint works with.
pub struct Canvas<'a> {
    pub target: Target<'a>,
    /// `None`: there is no picture of this size, so the new one is painted whole.
    pub source: Option<Source<'a>>,
    /// What the target lacks of the source; `None`: everything.
    pub owed: Option<&'a [Rect]>,
}

/// The hold on the memory of one picture: its target, to write, and the source, to read. It can go to another thread and
/// come back. Dropped, it frees nothing that somebody else still holds, and the pool keeps the target open: the holder gives
/// it back ([`Pool::commit`], [`Pool::give_back`]).
#[derive(Debug)]
pub struct Leases {
    target: Arc<Memory>,
    source: Option<Arc<Memory>>,
    age: u32,
    owed: Option<Vec<Rect>>,
    /// Something may have been written into the target.
    written: bool,
}

impl Leases {
    /// The size of the picture, device px.
    pub fn size(&self) -> (i32, i32) {
        (self.target.w, self.target.h)
    }

    /// How many commits ago the target's pixels were the window's; 0: they are not known.
    pub fn age(&self) -> u32 {
        self.age
    }

    /// What the target lacks of the source; `None`: everything.
    pub fn owed(&self) -> Option<&[Rect]> {
        self.owed.as_deref()
    }

    /// The target and the source, to paint with. From here on the target's old pixels count as gone.
    pub fn canvas(&mut self) -> Canvas<'_> {
        self.written = true;
        let t = &self.target;
        // SAFETY: the pool gave out this one lease for the target and gives out no other before this one ends, so the
        // slice is the only reference to the words; `&mut self` keeps it the only one of this lease.
        let px = unsafe { std::slice::from_raw_parts_mut(t.px.as_ptr(), t.words()) };
        Canvas {
            target: Target {
                px,
                w: t.w,
                h: t.h,
                stride: t.stride,
                origin: (0, 0),
            },
            source: self.source.as_deref().map(|s| Source {
                px: read(s),
                stride: s.stride,
            }),
            owed: self.owed.as_deref(),
        }
    }

    /// A copy of the target's pixels, rows packed (a test, a picture for a file).
    pub fn pixels(&self) -> Vec<u32> {
        packed(&self.target)
    }

    /// A copy of the source's pixels, rows packed.
    pub fn source_pixels(&self) -> Option<Vec<u32>> {
        self.source.as_deref().map(packed)
    }

    /// The target's memory, to see when it goes.
    pub fn memory(&self) -> Weak<Memory> {
        Arc::downgrade(&self.target)
    }

    /// The source's memory, to see when it goes.
    pub fn source_memory(&self) -> Option<Weak<Memory>> {
        self.source.as_ref().map(Arc::downgrade)
    }
}

/// The words of M, which nobody writes while its lease lives.
fn read(m: &Memory) -> &[u32] {
    // SAFETY: a target is written through `&mut Leases` only, and a source is no target while a lease on it lives.
    unsafe { std::slice::from_raw_parts(m.px.as_ptr(), m.words()) }
}

fn packed(m: &Memory) -> Vec<u32> {
    let w = m.w as usize;
    let rows = read(m).chunks(m.stride.max(1));
    rows.flat_map(|r| &r[..w]).copied().collect()
}

/// Why there is no target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused<E> {
    /// A target is open already: its picture is on its way.
    Open,
    /// No buffer may be written into: a release is needed first.
    Busy,
    /// The memory of a new buffer could not be made.
    Memory(E),
}

/// A picture that [`Pool::commit`] took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    /// The buffer's number.
    pub id: usize,
    /// Nothing of the picture is on the screen yet: all of it is new.
    pub whole: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Free,
    /// The target: [`Pool::begin`] gave out its leases.
    Begun,
    /// Committed; the compositor has it until [`Pool::released`].
    Held,
}

#[derive(Debug)]
struct Buffer {
    /// Never used again for another buffer of the pool.
    id: usize,
    memory: Arc<Memory>,
    state: State,
}

impl Buffer {
    fn size(&self) -> (i32, i32) {
        (self.memory.w, self.memory.h)
    }
}

/// The buffers of one window.
#[derive(Debug)]
pub struct Pool {
    buffers: Vec<Buffer>,
    /// The ages of `buffers` and what they owe, in the same order.
    slots: Slots,
    next_id: usize,
    /// Buffers that the pool dropped on its own; `trim` reports them.
    gone: Vec<usize>,
    /// The size of the latest `begin`.
    size: (i32, i32),
    /// The time of the latest `begin`.
    active_ns: u64,
}

/// The bytes between rows: 4 per pixel, rounded up to 256.
pub fn stride_for(w: i32) -> i32 {
    (4 * w.max(1) + 255) & !255
}

/// `damage` as at most `MAX_RECTS` rectangles: empty ones dropped, the bounding box when there are more.
pub fn merged(damage: &[Rect]) -> Vec<Rect> {
    let mut v: Vec<Rect> = damage.iter().copied().filter(|r| !r.is_empty()).collect();
    if v.len() > MAX_RECTS {
        let b = v.iter().skip(1).fold(v[0], |a, r| a.bounds(r));
        v = vec![b];
    }
    v
}

impl Default for Pool {
    fn default() -> Pool {
        Pool {
            buffers: Vec::new(),
            slots: Slots::new(Rules {
                size: MAX_BUFFERS,
                into_held: false,
                into_newest: false,
            }),
            next_id: 0,
            gone: Vec::new(),
            size: (0, 0),
            active_ns: 0,
        }
    }
}

impl Pool {
    pub fn new() -> Pool {
        Pool::default()
    }

    fn drop_buffer(&mut self, at: usize) {
        self.gone.push(self.buffers.remove(at).id);
        self.slots.remove(at);
    }

    /// The place of the open target.
    fn begun(&self) -> Option<usize> {
        self.buffers.iter().position(|b| b.state == State::Begun)
    }

    /// The place of the target of LEASES, while it is open.
    fn target_of(&self, leases: &Leases) -> Option<usize> {
        self.begun()
            .filter(|&at| Arc::ptr_eq(&self.buffers[at].memory, &leases.target))
    }

    /// The leases for a picture of `size` at `now_ns`. MAKE makes the memory of a new buffer with that number. Free
    /// buffers of another size go (`trim` reports them).
    pub fn begin<E>(
        &mut self,
        size: (i32, i32),
        now_ns: u64,
        make: impl FnOnce(usize) -> Result<Memory, E>,
    ) -> Result<Leases, Refused<E>> {
        if self.begun().is_some() {
            return Err(Refused::Open);
        }
        (self.size, self.active_ns) = (size, now_ns);
        while let Some(at) = self
            .buffers
            .iter()
            .position(|b| b.state == State::Free && b.size() != size)
        {
            self.drop_buffer(at);
        }
        let held = |at: usize| self.buffers[at].state != State::Free;
        let at = self.slots.pick(held).ok_or(Refused::Busy)?.slot;
        if at == self.buffers.len() {
            let memory = Arc::new(make(self.next_id).map_err(Refused::Memory)?);
            self.buffers.push(Buffer {
                id: self.next_id,
                memory,
                state: State::Free,
            });
            self.slots.add();
            self.next_id += 1;
        }
        self.buffers[at].state = State::Begun;
        let newest = self.slots.newest().map(|n| &self.buffers[n]);
        let source = newest
            .filter(|b| b.size() == size)
            .map(|b| Arc::clone(&b.memory));
        Ok(Leases {
            target: Arc::clone(&self.buffers[at].memory),
            age: self.slots.age(at),
            owed: match source {
                Some(_) => self.slots.owed(at).map(<[Rect]>::to_vec),
                None => None,
            },
            source,
            written: false,
        })
    }

    /// Whether LEASES are of the target that is open now.
    pub fn is_open(&self, leases: &Leases) -> bool {
        self.target_of(leases).is_some()
    }

    /// The picture of LEASES goes to the compositor; DAMAGE is what differs in it from the source. Its buffer is the source
    /// now, and each other one owes the damage. `None`: the target is not open any more (its connection or its window went),
    /// so there is nothing to show.
    pub fn commit(&mut self, leases: Leases, damage: &[Rect]) -> Option<Shown> {
        let at = self.target_of(&leases)?;
        let (w, h) = leases.size();
        let all = Rect::new(Px(0), Px(0), Px(w), Px(h));
        let whole = leases.source.is_none();
        // a picture of another size says nothing about them
        for other in 0..self.buffers.len() {
            if self.buffers[other].size() != (w, h) {
                self.slots.forget(other);
            }
        }
        let changed: Vec<Rect> = if whole {
            vec![all]
        } else {
            damage.iter().map(|d| d.intersect(&all)).collect()
        };
        self.slots.commit(at, &changed);
        self.buffers[at].state = State::Held;
        Some(Shown {
            id: self.buffers[at].id,
            whole,
        })
    }

    /// The picture of LEASES is not shown (it was dropped, or there was none to paint). What was written into the target is
    /// described by no commit: its pixels are not known any more. Whether the target was open.
    pub fn give_back(&mut self, leases: Leases) -> bool {
        let Some(at) = self.target_of(&leases) else {
            return false;
        };
        if leases.written {
            self.slots.forget(at);
        }
        self.buffers[at].state = State::Free;
        true
    }

    /// The compositor is done with buffer ID. One of an outdated size goes; a number that the pool does not have, or one
    /// that nobody held, is ignored (a release can come late).
    pub fn released(&mut self, id: usize) {
        let held = |b: &Buffer| b.id == id && b.state == State::Held;
        let Some(at) = self.buffers.iter().position(held) else {
            return;
        };
        if self.buffers[at].size() == self.size {
            self.buffers[at].state = State::Free;
        } else {
            self.drop_buffer(at);
        }
    }

    /// The compositor went, and with it all that it held and showed. The buffers of an open picture go, its target and its
    /// source: its paint may still run, and what it answers is for nobody. The others are free, with pixels that are on no
    /// screen: the next picture is a whole one.
    pub fn lost(&mut self) {
        for at in (0..self.buffers.len()).rev() {
            let b = &mut self.buffers[at];
            // a lease beside the pool's own hold: somebody writes or reads there
            if Arc::strong_count(&b.memory) > 1 {
                self.drop_buffer(at);
            } else {
                b.state = State::Free;
                self.slots.forget(at);
            }
        }
    }

    /// The numbers of the buffers that went since the last call; after [`IDLE_NS`] without a `begin`, every free buffer but
    /// the newest goes too (one stays, whatever its state).
    pub fn trim(&mut self, now_ns: u64) -> Vec<usize> {
        if now_ns.saturating_sub(self.active_ns) > IDLE_NS {
            while self.buffers.len() > 1 {
                let newest = self.slots.newest();
                let free = |&at: &usize| self.buffers[at].state == State::Free;
                let Some(at) = (0..self.buffers.len())
                    .filter(free)
                    .find(|at| Some(*at) != newest)
                else {
                    break;
                };
                self.drop_buffer(at);
            }
        }
        std::mem::take(&mut self.gone)
    }

    /// The number of buffers the pool keeps.
    pub fn live(&self) -> usize {
        self.buffers.len()
    }
}

/// The tallest ring buffer, in rows (a GPU texture limit some compositors hit past it).
pub const RING_MAX_ROWS: i32 = 8192;

/// The rows of an own-output layer's buffers: each is `height` rows tall and shows the `view_h` rows from `offset`
/// (the viewport's source).  A full-window scroll moves the offset instead of the pixels, so rows keep their place in
/// the buffer and only the exposed ones are drawn.  Every buffer of the layer shares these row coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ring {
    pub height: i32,
    pub offset: i32,
}

/// What a scroll did to a ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingStep {
    /// The view moved within the buffer: draw the exposed rows.
    Moved,
    /// The view would have left the buffer, so it went back to the middle: draw the whole view there.
    Rebased,
}

impl Ring {
    /// A ring for a view of `view_h` rows: `min(2 * view_h, RING_MAX_ROWS)` rows (never fewer than the view), the view
    /// in the middle.
    pub fn new(view_h: i32) -> Ring {
        let v = view_h.max(0);
        let height = v.saturating_mul(2).min(RING_MAX_ROWS).max(v);
        Ring {
            height,
            offset: (height - v) / 2,
        }
    }

    /// The content moved by `dy` rows (negative: up); the view's offset moves by `-dy`.  When the view would leave the
    /// buffer, the offset goes back to the middle.
    pub fn scroll(&mut self, dy: i32, view_h: i32) -> RingStep {
        let v = view_h.max(0);
        let to = self.offset as i64 - dy as i64;
        if to >= 0 && to + v as i64 <= self.height as i64 {
            self.offset = to as i32;
            RingStep::Moved
        } else {
            self.offset = (self.height - v).max(0) / 2;
            RingStep::Rebased
        }
    }

    /// `r`, in the view's coordinates, in the buffer's.
    pub fn to_buffer(&self, r: Rect) -> Rect {
        r.translate(Px(0), Px(self.offset))
    }

    /// The row ranges, `start..end` (empty when `start == end`), more than `view_h / 2` rows above and below the view:
    /// the shell may release their pages.
    pub fn punch_rows(&self, view_h: i32) -> [(i32, i32); 2] {
        let v = view_h.max(0);
        let margin = v / 2;
        let above = (self.offset - margin).clamp(0, self.height);
        let below =
            (self.offset as i64 + v as i64 + margin as i64).clamp(0, self.height as i64) as i32;
        [(0, above), (below, self.height)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvardi::Px;

    #[test]
    fn stride_is_256_aligned() {
        assert_eq!(stride_for(1), 256);
        assert_eq!(stride_for(64), 256);
        assert_eq!(stride_for(65), 512);
    }

    #[test]
    fn many_rects_merge_to_the_bounding_box() {
        let rs: Vec<Rect> = (0..40)
            .map(|i| Rect::new(Px(i), Px(0), Px(1), Px(1)))
            .collect();
        assert_eq!(merged(&rs), vec![Rect::new(Px(0), Px(0), Px(40), Px(1))]);
    }

    #[test]
    fn ring_rebases_at_its_end() {
        let mut r = Ring::new(100);
        assert_eq!((r.height, r.offset), (200, 50));
        // the content moves up: the view moves down the buffer
        assert_eq!(r.scroll(-30, 100), RingStep::Moved);
        assert_eq!(r.offset, 80);
        assert_eq!(
            r.to_buffer(Rect::new(Px(0), Px(70), Px(10), Px(30))),
            Rect::new(Px(0), Px(150), Px(10), Px(30))
        );
        assert_eq!(r.scroll(-20, 100), RingStep::Moved);
        assert_eq!(r.offset, 100, "the view ends at the buffer's last row");
        assert_eq!(r.scroll(-1, 100), RingStep::Rebased);
        assert_eq!(r.offset, 50, "back to the middle");
        // and the other way
        assert_eq!(r.scroll(50, 100), RingStep::Moved);
        assert_eq!(r.offset, 0);
        assert_eq!(r.scroll(1, 100), RingStep::Rebased);
        assert_eq!(r.offset, 50);
        // a jump past the whole buffer rebases too
        assert_eq!(r.scroll(i32::MIN, 100), RingStep::Rebased);
        assert_eq!(r.scroll(i32::MAX, 100), RingStep::Rebased);
        assert_eq!(r.offset, 50);
    }

    #[test]
    fn ring_punch_rows_outside_the_view() {
        let mut r = Ring::new(100);
        // centred: nothing is more than 50 rows away from the view
        assert_eq!(r.punch_rows(100), [(0, 0), (200, 200)]);
        r.scroll(-40, 100);
        assert_eq!(r.offset, 90);
        assert_eq!(r.punch_rows(100), [(0, 40), (200, 200)]);
        r.scroll(80, 100);
        assert_eq!(r.offset, 10);
        assert_eq!(r.punch_rows(100), [(0, 0), (160, 200)]);
        // a view at most half the buffer: both sides
        let mut big = Ring::new(1000);
        big.height = 4000;
        big.offset = 1500;
        assert_eq!(big.punch_rows(1000), [(0, 1000), (3000, 4000)]);
    }

    #[test]
    fn ring_caps_at_8192() {
        let r = Ring::new(5000);
        assert_eq!((r.height, r.offset), (8192, 1596));
        assert_eq!(Ring::new(4096).height, 8192);
        // a view taller than the cap gets a buffer its own height: every scroll rebases
        let mut tall = Ring::new(9000);
        assert_eq!((tall.height, tall.offset), (9000, 0));
        assert_eq!(tall.scroll(-1, 9000), RingStep::Rebased);
        assert_eq!(
            Ring::new(0),
            Ring {
                height: 0,
                offset: 0
            }
        );
    }
}
