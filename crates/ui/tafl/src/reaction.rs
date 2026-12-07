//! Reactions: a side effect when something changes (spec §7.8). A reaction watches one cell (a state or a formula) and
//! runs after the write transaction that changed it has committed, in the next frame's write phase, with a `Wr` of its
//! own and the cell's last value: several changes before it runs are one run. Never inside a formula or a layout (it
//! takes a `&mut Wr`, which a formula cannot have). A reaction that writes the cell it watches is refused and dropped;
//! one that keeps running through other reactions stops after 3 runs in one frame. Both leave one notice.
//!
//! A reaction is a watcher formula (it reads the source, so a change marks it like any reader) and an entry in the
//! engine's list; the frame brings each watcher up to date and runs the reaction when the watcher's value changed. An
//! idle engine has clean watchers: nothing runs, nothing wakes.

use std::rc::Rc;

use crate::cell::{CellId, Formula, Origin, Stage, State, Value};
use crate::engine::Engine;
use crate::rd::{Rd, Wr};
use crate::slab::SlabId;

/// How many times one reaction may run in one frame.
const MAX_RUNS: u32 = 3;

/// What a reaction can watch: a state or a formula cell.
pub trait Source<T> {
    fn cell(self) -> CellId;
    fn read(self, r: &Rd) -> T;
}

impl<T: Value> Source<T> for State<T> {
    fn cell(self) -> CellId {
        self.id()
    }
    fn read(self, r: &Rd) -> T {
        self.get(r)
    }
}

impl<T: Value> Source<T> for Formula<T> {
    fn cell(self) -> CellId {
        self.id()
    }
    fn read(self, r: &Rd) -> T {
        self.get(r)
    }
}

/// A reaction's handle: dropped with its slab, or by [`Engine::drop_reaction`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ReactionId(pub(crate) CellId);

/// A live reaction: its watcher cell, the cell it watches, its runs in this frame, and its body.
pub(crate) struct Reaction {
    watch: CellId,
    source: CellId,
    runs: u32,
    body: Rc<dyn Fn(&mut Wr)>,
}

impl Engine {
    /// Run RUN with a write transaction and SOURCE's new value each time a committed write changed SOURCE (in the next
    /// frame). The reaction lives in slab S and goes with it.
    pub fn on_change<T: Value>(
        &mut self,
        s: SlabId,
        source: impl Source<T> + Copy + 'static,
        run: impl Fn(&mut Wr, T) + 'static,
    ) -> ReactionId {
        let watch = self.formula(s, Stage::Formula, move |r| source.read(r));
        // the value now is the baseline: only a later change runs the reaction
        let e: &Engine = self;
        e.core.update(e, watch.id().idx);
        let body: Rc<dyn Fn(&mut Wr)> = Rc::new(move |w: &mut Wr| {
            let v = w.peek::<T>(watch.id());
            run(w, v);
        });
        self.reactions.push(Reaction {
            watch: watch.id(),
            source: source.cell(),
            runs: 0,
            body,
        });
        ReactionId(watch.id())
    }

    /// Drop reaction R: it never runs again.
    pub fn drop_reaction(&mut self, r: ReactionId) {
        self.reactions.retain(|x| x.watch != r.0);
    }

    /// The frame's write phase: each reaction whose watched cell changed runs, until none does (each at most
    /// [`MAX_RUNS`] times).
    pub(crate) fn react(&mut self) {
        if self.reactions.is_empty() {
            return;
        }
        for r in &mut self.reactions {
            r.runs = 0;
        }
        loop {
            let mut ran = false;
            let mut i = 0;
            while i < self.reactions.len() {
                let (watch, source) = (self.reactions[i].watch, self.reactions[i].source);
                if !self.core.is_live(watch) {
                    self.reactions.remove(i);
                    continue;
                }
                let e: &Engine = self;
                if !e.core.update(e, watch.idx) {
                    i += 1;
                    continue;
                }
                if self.reactions[i].runs == MAX_RUNS {
                    self.reactions.remove(i);
                    tracing::warn!(cell = source.idx, "a reaction loop was stopped");
                    self.states.notice(format!(
                        "a reaction stopped after {MAX_RUNS} runs in one frame: its writes keep changing the cell it \
                         watches"
                    ));
                    continue;
                }
                self.reactions[i].runs += 1;
                let body = self.reactions[i].body.clone();
                self.core.guard.set(Some((source.idx, false)));
                self.write(Origin::Model, |w| body(w));
                if let Some((_, true)) = self.core.guard.take() {
                    self.reactions.remove(i);
                    tracing::warn!(cell = source.idx, "a reaction wrote the cell it watches");
                    self.states.notice(
                        "a reaction writes the cell it watches: the write was refused and the reaction removed"
                            .to_string(),
                    );
                    continue;
                }
                ran = true;
                i += 1;
            }
            if !ran {
                return;
            }
        }
    }
}
