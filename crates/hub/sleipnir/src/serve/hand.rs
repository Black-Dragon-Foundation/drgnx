//! `serve` driven by hand (the runner model, prevention D, door 2; `docs/develop/sleipnir.md`, "Platforms"): the loop's
//! own steps (a frame, a tick, an event) without its thread, its link or its classes. Each blocking call waits in a list
//! until the driver runs it or refuses it (deferred calls), so the driver, not threads, decides the order of every end.
//! A restart of `serve` is [`Hand::end`], then [`Hand::start`] over the same runner folder and the same fake units.
//! Test builds and the `fake-platform` feature only.

use super::platform::Platform;
use super::{Config, Next, Serve};
use hofr::Frame;
use std::io::Write;

/// What the platform or the link's writer tells the loop, as the driver gives it.
pub enum HandEvent {
    /// The OS says these attempts' folders changed.
    Changed(Vec<(String, u32)>),
    /// The OS says these attempts' units changed.
    UnitChanged(Vec<(String, u32)>),
    /// The link's writer took its queue back down to its mark.
    Drained,
    /// The platform's memory-pressure trigger fired.
    Pressure,
    /// The platform's source of presence says the machine's sessions.
    Presence(jord::sessions::Seen),
}

/// A blocking call that waits for the driver: its number, its label and the attempt it holds (none: no attempt).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingCall {
    pub id: u64,
    pub label: &'static str,
    pub key: Option<(String, u32)>,
}

/// One `serve` driven by hand: each step returns false when `serve` stops (the loop would end).
pub struct Hand<W: Write + 'static> {
    s: Serve<W>,
}

impl<W: Write + 'static> Hand<W> {
    /// `serve` on PLATFORM with CFG, writing its frames to OUT, its calls deferred; its start's cleanup pass has run (as
    /// the loop runs it, before its first frame).
    pub fn start(
        b: &saman::Blocking,
        cfg: Config,
        out: W,
        platform: Box<dyn Platform>,
    ) -> villa::Result<Hand<W>> {
        let mut s = Serve::with_platform(b, cfg, out, platform)?;
        s.calls.defer();
        s.cleanup(b);
        Ok(Hand { s })
    }

    /// A frame from the hub, as the loop takes it.
    pub fn frame(&mut self, b: &saman::Blocking, f: Frame) -> bool {
        let _plane = saman::plane::enter("serve-loop");
        self.s.last_frame = stund::Instant::now();
        self.s.heard(&f);
        self.s.handle(b, f) == Next::Go
    }

    /// The loop's tick (it follows every frame and event on the live loop; the driver calls it when it chooses).
    pub fn tick(&mut self, b: &saman::Blocking) -> bool {
        let _plane = saman::plane::enter("serve-loop");
        self.s.tick(b) == Next::Go
    }

    /// An event from the platform or the link's writer, as the loop takes it.
    pub fn event(&mut self, _b: &saman::Blocking, ev: HandEvent) -> bool {
        let _plane = saman::plane::enter("serve-loop");
        match ev {
            HandEvent::Changed(keys) => self.s.dirty.extend(keys),
            HandEvent::UnitChanged(keys) => {
                self.s.dirty.extend(keys.iter().cloned());
                self.s.unit_dirty.extend(keys);
            }
            HandEvent::Drained => {}
            HandEvent::Pressure => self.s.pressure_event(),
            HandEvent::Presence(seen) => self.s.presence_event(&seen),
        }
        true
    }

    /// A bundle's import waits at most LIMIT for its mirror's writer.
    pub fn set_lock_limit(&mut self, limit: std::time::Duration) {
        self.s.lock_limit = limit;
    }

    /// The calls that wait for the driver, oldest first.
    pub fn pending_calls(&self) -> Vec<PendingCall> {
        self.s
            .calls
            .pending()
            .into_iter()
            .map(|(id, label, key)| PendingCall { id, label, key })
            .collect()
    }

    /// Whether the loop rests ([`super::RestAsk`]).
    pub fn at_rest(&self) -> bool {
        self.s.at_rest()
    }

    /// Call ID runs now, on the driver's thread (off the control plane, as a class's thread), and its end is applied as
    /// the loop applies it. A call that does not wait does nothing. False: `serve` stops.
    pub fn run_call(&mut self, b: &saman::Blocking, id: u64) -> bool {
        let Some((_label, work)) = self.s.calls.take_deferred(id, true) else {
            return true;
        };
        let done = work(b);
        let _plane = saman::plane::enter("serve-loop");
        self.s.call_done(b, id, Ok(done)) == Next::Go
    }

    /// Call ID is refused as a full class refuses it: its end gets that refusal (`Unavailable`). A call that does not wait
    /// does nothing. False: `serve` stops.
    pub fn refuse_call(&mut self, b: &saman::Blocking, id: u64) -> bool {
        let Some((label, _work)) = self.s.calls.take_deferred(id, false) else {
            return true;
        };
        let _plane = saman::plane::enter("serve-loop");
        let refused = villa::Error::unavailable(format!(
            "the call `{label}` was refused: its blocking class is full"
        ));
        self.s.call_done(b, id, Err(refused)) == Next::Go
    }

    /// The end of `serve` (its runner folder's lock is let go; the fake's units stay).
    pub fn end(self, b: &saman::Blocking) {
        self.s.end(b);
    }
}
