//! `serve`'s loop (serve frame loop design): one thread reads the hub's frames, the loop handles them, the ends of its
//! calls and the events of `serve`'s own threads, and ticks; one writer thread writes its frames ([`super::outbox`]).
//! The loop's beat (`serve-owner`) is busy while it handles one; a watchdog thread says when it stands still.

use super::platform::{self, Platform};
use super::starting::{self, Linked};
use super::{Arrived, Config, Event, Next, Serve, calls, outbox};
use hofr::FrameReader;
use std::io::{BufReader, Read, Write};
use std::sync::mpsc;
use stund::Instant;

/// `serve`'s own log (serve frame loop design, item 6): `<ROOT>/log/serve-<day>.jsonl` (0700 folder, 0600 files, the
/// newest 7 kept), and its `eline!` lines go there from now on (and to stderr through the log's worker, so a hub's
/// pipe that does not drain holds no thread). Held until `serve` ends.
pub fn start_log(
    b: &saman::Blocking,
    root: &std::path::Path,
) -> villa::Result<annall::daily::Guard> {
    use std::os::unix::fs::PermissionsExt;
    let dir = root.join("log");
    let io = |e: std::io::Error| villa::Error::io(format!("{}: {e}", dir.display()));
    eitri::fs::create_dir_all(b, &dir).map_err(io)?;
    eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o700)).map_err(io)?;
    let guard = annall::daily::init_named(b, &dir, "serve").map_err(io)?;
    annall::daily::route_lines();
    Ok(guard)
}

/// Runs `serve` with CFG on INPUT and OUTPUT until the link ends; the exit status.
pub fn run<R: Read + Send + 'static, W: Write + Send + 'static>(
    b: &saman::Blocking,
    cfg: Config,
    input: R,
    output: W,
) -> i32 {
    run_on(b, cfg, input, output, |c| platform::native(b, c))
}

/// [`run`] on the platform MAKE builds for the config (the machine's own: [`platform::native`]). The loop writes to
/// OUTPUT only through its writer thread ([`outbox`]): the frames queued before the end go out before this returns.
pub fn run_on<R: Read + Send + 'static, W: Write + Send + 'static>(
    b: &saman::Blocking,
    cfg: Config,
    input: R,
    output: W,
    make: impl FnOnce(&Config) -> villa::Result<Box<dyn Platform>>,
) -> i32 {
    run_said(
        b,
        cfg,
        input,
        output,
        make,
        Box::new(|line| annall::eline!("{line}")),
    )
}

/// [`run_on`] for a test; TOLD gets the way to ask the loop whether it rests ([`super::RestAsk`]), before its first turn.
#[cfg(any(test, feature = "fake-platform"))]
pub fn run_asked<R: Read + Send + 'static, W: Write + Send + 'static>(
    b: &saman::Blocking,
    cfg: Config,
    input: R,
    output: W,
    make: impl FnOnce(&Config) -> villa::Result<Box<dyn Platform>>,
    told: impl FnOnce(super::RestAsk),
) -> i32 {
    run_told(
        b,
        cfg,
        input,
        output,
        make,
        Box::new(|line| annall::eline!("{line}")),
        |events| told(super::RestAsk(events.clone())),
    )
}

/// The link's reader: each frame of INPUT to TX, in its order, and then its end. ARRIVED takes the moment of each one.
pub(super) fn read_link<R: Read>(input: R, tx: &mpsc::Sender<Event>, arrived: &Arrived) {
    let mut r = FrameReader::new(BufReader::new(input));
    loop {
        let ev = match r.read() {
            Ok(Some(f)) => Event::Frame(f),
            Ok(None) => Event::End,
            Err(e) => Event::Broken(e.to_string()),
        };
        // before it is queued: the loop never finds an event whose moment it cannot see
        *saman::lock(arrived) = Instant::now();
        let last = !matches!(ev, Event::Frame(_));
        if tx.send(ev).is_err() || last {
            break;
        }
    }
}

/// [`run_on`], with the owner's watchdog saying each stand-still of the loop to SAY (`serve`'s log in [`run_on`]).
pub(super) fn run_said<R: Read + Send + 'static, W: Write + Send + 'static>(
    b: &saman::Blocking,
    cfg: Config,
    input: R,
    output: W,
    make: impl FnOnce(&Config) -> villa::Result<Box<dyn Platform>>,
    say: calls::Say,
) -> i32 {
    run_told(b, cfg, input, output, make, say, |_| {})
}

/// [`run_said`]; TOLD gets the loop's events when its start is over.
fn run_told<R: Read + Send + 'static, W: Write + Send + 'static>(
    b: &saman::Blocking,
    cfg: Config,
    input: R,
    output: W,
    make: impl FnOnce(&Config) -> villa::Result<Box<dyn Platform>>,
    say: calls::Say,
    told: impl FnOnce(&mpsc::Sender<Event>),
) -> i32 {
    let (out, writer) = match outbox::start(output, outbox::FRAMES) {
        Ok(o) => o,
        Err(e) => {
            annall::eline!("sleipnir serve: {e}");
            return 2;
        }
    };
    let rc = run_with(b, cfg, input, out, make, say, told);
    // the loop and its end of the queue are gone: the writer writes what is queued, then ends
    annall::done(
        saman::join(b, writer).map_err(|_| "it panicked"),
        "the link's writer",
    );
    rc
}

/// [`run_on`]'s loop, writing to OUTPUT; its watchdog says to SAY, and TOLD gets its events.
fn run_with<R: Read + Send + 'static>(
    b2: &saman::Blocking,
    cfg: Config,
    input: R,
    output: outbox::Outbox,
    make: impl FnOnce(&Config) -> villa::Result<Box<dyn Platform>>,
    say: calls::Say,
    told: impl FnOnce(&mpsc::Sender<Event>),
) -> i32 {
    let backlog = output.backlog();
    let (tx, rx) = mpsc::channel();
    let ended = tx.clone();
    // the input is read from the first moment: its end ends the start too
    let arrived = Arrived::new(std::sync::Mutex::new(Instant::now()));
    let stamps = arrived.clone();
    let reading = saman::spawn_thread("serve-link", move |_b| read_link(input, &tx, &stamps));
    if let Err(e) = reading {
        annall::eline!("sleipnir serve: {e}");
        return 2;
    }
    let mut start = Linked::new(&rx, ended.clone(), output.clone(), starting::LOCK_WAIT);
    let made = make(&cfg).and_then(|p| Serve::begin(b2, cfg, output, p, &mut start));
    let mut s = match made {
        Ok(s) => s,
        // no fault: the hub let the link go before the start was over
        Err(e) if start.gone() => {
            annall::eline!("sleipnir serve: {e}");
            return 0;
        }
        Err(e) => {
            annall::eline!("sleipnir serve: {e}");
            return if start.account_taken(e.message()) {
                super::account::TAKEN_RC
            } else {
                2
            };
        }
    };
    let (took, mut early) = start.done();
    if let Some(line) = took {
        annall::eline!("sleipnir serve: {line}");
    }
    s.arrived = Some(arrived.clone());
    // the writer tells the loop, as an event, when its queue falls back to the mark: no timer asks
    let drained = ended.clone();
    backlog.on_low(move || {
        annall::done(drained.send(Event::Drained), "the loop's drained event");
    });
    s.backlog = Some(backlog);
    // the platform's memory-pressure trigger says when `ready` is read (no timer where it arms)
    let pressed = ended.clone();
    s.arm_pressure(b2, move || pressed.send(Event::Pressure).is_ok());
    // the platform's source of presence says the machine's sessions as events (no timer asks)
    let seen = ended.clone();
    s.arm_presence(b2, move |now| seen.send(Event::Presence(now)).is_ok());
    told(&ended);
    s.events = Some(ended);
    // the owner's beat: a watchdog thread says when the loop stands still at its start or in one frame, event or tick
    let beat = calls::owner_beat();
    let say = std::sync::Arc::new(say);
    if let Err(e) = calls::watch_owner(std::sync::Arc::downgrade(&beat), say.clone()) {
        annall::eline!("sleipnir serve: {e}");
    }
    beat.busy(3);
    let step = calls::Step::start(&beat, &say);
    s.cleanup(b2);
    drop(step);
    // the loop answers the hub: no call that waits runs on it (prevention B; the waits go to the call classes)
    let plane = saman::plane::enter("serve-loop");
    // the loop's every exit is a return of the closure: the serve then ends, and the jobs it paused go on
    let (rc, why) = (|| loop {
        beat.idle();
        // what came during the start goes first, in its order; then the loop wakes on an event, or at the nearest deadline
        // no event can replace ([`Serve::next_wait`])
        let got = match early.pop_front() {
            Some(e) => Ok(e),
            None => saman::recv_timeout(b2, &rx, s.next_wait()),
        };
        beat.busy(match &got {
            Ok(e) => e.beat(),
            Err(_) => 2,
        });
        // the event and the tick after it; a step past the budget says its length at its end, an exit's too
        let _step = calls::Step::start(&beat, &say);
        match got {
            Ok(Event::Frame(f)) => {
                s.last_frame = Instant::now();
                s.heard(&f);
                if s.handle(b2, f) == Next::Stop {
                    return (0, "the hub said bye, or did not read an answer");
                }
            }
            Ok(Event::Done(id, done)) => {
                if s.call_done(b2, id, done) == Next::Stop {
                    return (0, "the hub did not read a call's answer");
                }
            }
            Ok(Event::TelemetryDay) => {
                if s.telemetry_day() == Next::Stop {
                    return (0, "the hub did not read a frame");
                }
            }
            Ok(Event::Telemetry(f)) => {
                // an item's waiter is done when its `item-free` goes up
                if let hofr::Frame::ItemFree { item } = &f {
                    s.item_waits.remove(item);
                }
                if s.send(&f) == Next::Stop {
                    return (0, "the hub did not read a frame");
                }
            }
            // the OS says attempts' folders changed: the next pump pass reads exactly them
            Ok(Event::Changed(keys)) => s.dirty.extend(keys),
            Ok(Event::UnitChanged(keys)) => {
                s.dirty.extend(keys.iter().cloned());
                s.unit_dirty.extend(keys);
            }
            // no state to take: the tick that follows every event runs the pump, and the attempts it left stay in `dirty`
            Ok(Event::Drained) => {}
            Ok(ev @ (Event::StreamLink { .. } | Event::Stream(_))) => {
                if s.on_stream_event(ev) == Next::Stop {
                    return (0, "the hub did not read a frame");
                }
            }
            Ok(Event::Pressure) => s.pressure_event(),
            Ok(Event::Presence(seen)) => s.presence_event(&seen),
            Ok(Event::Cleaned) => s.cleaned(b2),
            Ok(Event::OutputLet(id)) => s.output_let(&id),
            #[cfg(any(test, feature = "fake-platform"))]
            Ok(Event::Rest(said)) => s.rest_asks.push(said),
            Ok(Event::Freeing { step, bytes }) => s.freeing(step, bytes),
            // only a start waits for the lock; a claim that comes here goes with the event
            Ok(Event::RootLock(_)) => {}
            // an end without `bye` is the hub's link-lost; the attempts run on in their units
            Ok(Event::End) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return (0, "its input ended");
            }
            Ok(Event::Broken(e)) => {
                annall::eline!("sleipnir serve: the channel: {e}");
                return (1, "its input broke");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        beat.busy(2);
        if s.tick(b2) == Next::Stop {
            return (0, "the link is silent, or the hub does not read");
        }
        #[cfg(any(test, feature = "fake-platform"))]
        s.tell_rest();
    })();
    // the end may wait (the attempts it paused, the writer): it comes after the last answer
    drop(plane);
    s.end(b2);
    // how long the folder stayed held after the hub's last word: what the next `serve` had to wait
    annall::eline!(
        "sleipnir serve: ended: {why}, {} ms after the link's last word",
        saman::lock(&arrived).elapsed().as_millis()
    );
    rc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] (serve frame loop design, item 6: a remote runner's stderr was lost with the hub's ssh session) `serve`'s
    /// lines reach its own log under its folder.
    #[test]
    fn serve_lines_reach_its_log() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let guard = start_log(b, d.path()).unwrap();
            annall::eline!("sleipnir serve: a line for the log");
            drop(guard);
            let log = d.path().join("log");
            let text: String = eitri::fs::read_dir(b, &log)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("serve-"))
                .map(|e| eitri::fs::read_to_string(b, e.path()).unwrap())
                .collect();
            assert!(
                text.contains("sleipnir serve: a line for the log"),
                "{}: {text:?}",
                log.display()
            );
        })
        .unwrap();
    }
}
