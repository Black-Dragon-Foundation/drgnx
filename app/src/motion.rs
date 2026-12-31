//! What a scroll does after its input: the glide of a wheel's notch, and the run-out of a touchpad after the fingers
//! lift. One owner: the motions of each window, moved by its frames on the clock, never by a timer. A new scroll of the
//! same thing adds to its motion or ends it; a touch, a click or a key ends those of the window.
//!
//! Both are one curve: of the way `left`, `left * (1 - e^(-k t))` is done after `t`. A frame moves what is done since the
//! frame before; at less than a device px the rest is moved and the motion ends.

use kvardi::Lp;
use mynd::{BlockId, Wheel};
use skel::event::{NHSHELL_MOD_SHIFT, NHSHELL_SCROLL_FINGER, ScrollEv};
use std::collections::VecDeque;
use std::time::Duration;

use crate::frame::{App, Changed};

/// The settings (defined by the shipped settings file).
const WHEEL_LINES: &str = "ui.scroll.wheel-lines";
const TOUCHPAD_SPEED: &str = "ui.scroll.touchpad-speed";
const GLIDE: &str = "ui.scroll.glide";
const GLIDE_TIME: &str = "ui.scroll.glide-time";

/// GTK multiplies a touchpad's distance by this, for the way and for the speed at the lift
/// (`gtkscrolledwindow.c`, `MAGIC_SCROLL_FACTOR`): the setting's 1.0 is what other programs do.
const GTK_TOUCHPAD: f32 = 2.5;
/// The events whose speed a run-out starts with: those of this last time (GTK's).
const HISTORY: Duration = Duration::from_millis(150);
/// A run-out's speed falls by the factor e in a quarter of a second (GTK's `4 t`).
const RUN_OUT: f32 = 4.0;
/// A glide's way left falls under a pixel after about this many of its time constants.
const GLIDE_CONSTANTS: f32 = 4.3;

/// A way that is being gone.
struct Run {
    at: (Lp, Lp),
    target: BlockId,
    /// The way of the whole curve, logical px, down when positive; its rate, 1/s; its start; and what is done of it.
    left: f32,
    rate: f32,
    from: stund::Instant,
    done: f32,
    run_out: bool,
}

/// The motions of the windows.
#[derive(Default)]
pub(crate) struct Motion {
    runs: Vec<(u64, Run)>,
    /// The last moves of the fingers on a touchpad over a window: when, and how far (logical px, speed included).
    touch: Vec<(u64, VecDeque<(stund::Instant, f32)>)>,
}

impl Motion {
    /// Whether something of window OS still moves: it gets a frame after each frame.
    pub(crate) fn active(&self, os: u64) -> bool {
        self.runs.iter().any(|(w, _)| *w == os)
    }

    /// What moved in window OS stops where it is.
    pub(crate) fn end(&mut self, os: u64) {
        self.runs.retain(|(w, _)| *w != os);
        self.touch.retain(|(w, _)| *w != os);
    }

    /// The way PX more for TARGET of window OS, at the rate RATE: a motion of it that goes on keeps what it has left.
    fn add(
        &mut self,
        os: u64,
        (at, target): ((Lp, Lp), BlockId),
        px: f32,
        rate: f32,
        run_out: bool,
    ) {
        let now = stund::Instant::now();
        let same = |(w, r): &(u64, Run)| *w == os && r.target == target;
        let left = match self.runs.iter().position(same) {
            Some(i) => {
                let (_, r) = self.runs.remove(i);
                // a turn of the wheel the other way starts from here
                let rest = r.left - r.done;
                px + if rest.signum() == px.signum() {
                    rest
                } else {
                    0.0
                }
            }
            None => px,
        };
        self.runs.push((
            os,
            Run {
                at,
                target,
                left,
                rate,
                from: now,
                done: 0.0,
                run_out,
            },
        ));
    }

    /// The fingers moved DY over window OS.
    fn touched(&mut self, os: u64, dy: f32) {
        let now = stund::Instant::now();
        let at = match self.touch.iter().position(|(w, _)| *w == os) {
            Some(at) => at,
            None => {
                self.touch.push((os, VecDeque::new()));
                self.touch.len() - 1
            }
        };
        let moves = &mut self.touch[at].1;
        while moves
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) > HISTORY)
        {
            moves.pop_front();
        }
        moves.push_back((now, dy));
    }

    /// The fingers lifted from window OS: the speed they had, logical px a second.
    fn lifted(&mut self, os: u64) -> f32 {
        let now = stund::Instant::now();
        let Some(at) = self.touch.iter().position(|(w, _)| *w == os) else {
            return 0.0;
        };
        let (_, mut moves) = self.touch.remove(at);
        moves.retain(|(t, _)| now.saturating_duration_since(*t) <= HISTORY);
        let (Some(first), Some(last)) = (moves.front(), moves.back()) else {
            return 0.0;
        };
        let span = last.0.saturating_duration_since(first.0).as_secs_f32();
        if span < 0.001 {
            return 0.0;
        }
        moves.iter().map(|(_, dy)| dy).sum::<f32>() / span
    }
}

impl App {
    fn scroll_setting<T: skipan::SettingValue>(&self, key: &str) -> Option<T> {
        match self.settings.skipan().get::<T>(key) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("{key}: {e}");
                None
            }
        }
    }

    /// A wheel or a touchpad over window OS, where its pointer is.
    pub(crate) fn scroll(&mut self, os: u64, s: &ScrollEv) -> Changed {
        let Some((_, at)) = self.pointer.filter(|(over, _)| *over == os) else {
            return Changed::Nothing;
        };
        let at = self.lp_at(os, at);
        let notches = s.v120y != 0 || s.v120x != 0;
        let shift = self.mods & NHSHELL_MOD_SHIFT != 0;
        // any new scroll ends a run-out; a notch adds to a glide
        if !notches {
            self.motion.runs.retain(|(w, r)| *w != os || !r.run_out);
        }
        let moved = if notches {
            self.wheel_steps(os, at, s, shift)
        } else {
            self.fingers(os, at, s, shift)
        };
        if !moved {
            return Changed::Nothing;
        }
        // what is under the pointer moved
        self.docs.documents().hover(os, None);
        self.dirty(os)
    }

    /// Move what is at AT by each of BY; whether any moved.
    fn wheel_by(&mut self, os: u64, at: (Lp, Lp), by: impl IntoIterator<Item = Wheel>) -> bool {
        let docs = self.docs.documents();
        let mut moved = false;
        for by in by {
            moved |= docs.wheel(&mut self.engine, os, at, by);
        }
        moved
    }

    /// Notches of a wheel: whether something moved, or starts to.
    fn wheel_steps(&mut self, os: u64, at: (Lp, Lp), s: &ScrollEv, shift: bool) -> bool {
        let Some(target) = self.docs.docs().scroll_target(os, at) else {
            return false;
        };
        let Some(lines) = self.scroll_setting::<i64>(WHEEL_LINES) else {
            return false;
        };
        // the system's rule, as GTK has it: the height to the power of two thirds; a number of the user's replaces it
        let notch = match lines {
            0 => target.high.max(1.0).powf(2.0 / 3.0),
            n => n as f32 * target.line,
        };
        let px = |v: i32| v as f32 / 120.0 * notch;
        // a step of the wheel to the side moves twice as many columns as it moves lines
        let cols = |v: i32| 2.0 * v as f32 / 120.0 * if lines == 0 { 3.0 } else { lines as f32 };
        let side = (s.v120x != 0).then(|| Wheel::SideCols(cols(s.v120x)));
        let mut moved = self.wheel_by(os, at, side);
        if s.v120y == 0 {
            return moved;
        }
        // with shift a step down is a step to the side, where the text under the pointer has lines to show there
        if shift && self.wheel_by(os, at, [Wheel::SideCols(cols(s.v120y))]) {
            return true;
        }
        let glide = self.scroll_setting::<bool>(GLIDE).unwrap_or(false);
        let time = self.scroll_setting::<i64>(GLIDE_TIME).unwrap_or(0);
        if !glide || time <= 0 {
            self.motion.end(os);
            moved |= self.wheel_by(os, at, [Wheel::Px(px(s.v120y))]);
            return moved;
        }
        let rate = GLIDE_CONSTANTS * 1000.0 / time as f32;
        self.motion
            .add(os, (at, target.block), px(s.v120y), rate, false);
        true
    }

    /// Fingers on a touchpad, or a source with a distance: it follows at once, and runs out after the lift.
    fn fingers(&mut self, os: u64, at: (Lp, Lp), s: &ScrollEv, shift: bool) -> bool {
        let Some(speed) = self.scroll_setting::<f64>(TOUCHPAD_SPEED) else {
            return false;
        };
        let finger = s.source == NHSHELL_SCROLL_FINGER;
        let factor = speed as f32 * if finger { GTK_TOUCHPAD } else { 1.0 };
        let scale = self.scale_of(os);
        let px = |v: f64| scale.lp_len(v).0 * factor;
        let (dx, dy) = (px(s.dx), px(s.dy));
        // a touch that moves ends what a wheel's glide had left
        if s.dy != 0.0 || s.dx != 0.0 {
            self.motion.runs.retain(|(w, _)| *w != os);
        }
        let mut moved = false;
        if shift && s.dy != 0.0 && self.wheel_by(os, at, [Wheel::SidePx(dy)]) {
            moved = true;
        } else {
            let down = (s.dy != 0.0).then_some(Wheel::Px(dy));
            let side = (s.dx != 0.0).then_some(Wheel::SidePx(dx));
            moved |= self.wheel_by(os, at, down.into_iter().chain(side));
            if finger && s.dy != 0.0 {
                self.motion.touched(os, dy);
            }
        }
        if finger && s.stop != 0 {
            let way = self.motion.lifted(os) / RUN_OUT;
            let glide = self.scroll_setting::<bool>(GLIDE).unwrap_or(false);
            if glide
                && way.abs() >= 1.0
                && let Some(target) = self.docs.docs().scroll_target(os, at)
            {
                self.motion.add(os, (at, target.block), way, RUN_OUT, true);
                moved = true;
            }
        }
        moved
    }

    /// Window OS is about to make a frame: what moves in it is where its time says. A thing that can go no further, or
    /// that is not under its place any more, stops.
    pub(crate) fn step_motion(&mut self, os: u64) {
        if !self.motion.active(os) {
            return;
        }
        let now = stund::Instant::now();
        // one device px of the window
        let dot = 1.0 / self.displays.scale(os).unwrap_or_default().effective();
        let mut runs = std::mem::take(&mut self.motion.runs);
        runs.retain_mut(|(w, run)| {
            if *w != os {
                return true;
            }
            let still = self
                .docs
                .docs()
                .scroll_target(os, run.at)
                .is_some_and(|t| t.block == run.target);
            if !still {
                return false;
            }
            let t = now.saturating_duration_since(run.from).as_secs_f32();
            let mut at = run.left * (1.0 - (-run.rate * t).exp());
            let ends = (run.left - at).abs() < dot;
            if ends {
                at = run.left;
            }
            let step = at - run.done;
            run.done = at;
            let moved = step == 0.0 || self.wheel_by(os, run.at, [Wheel::Px(step)]);
            // a step under a device px shows nothing and is no end: the end of the text is
            !ends && (moved || step.abs() < 1.0)
        });
        self.motion.runs = runs;
    }
}
